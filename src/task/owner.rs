//! Send only to the original writer, through the official Codex queue.
//! Never treat a successful enqueue as a completed or even a started turn.
use super::{sessions::Client, *};
use std::time::Instant;

pub const QUEUED: &str = "等待原客户端接收";
pub const OBSERVING: &str = "原客户端执行中";
pub const DETACHED: &str = "已停止跟踪，请查原对话";
pub const MODEL_CONFLICT: &str = "占用且模型设置不同";

fn matches_model(t: &Task, s: &Session) -> bool {
    (t.model.is_empty() || t.model == s.model) && (t.effort.is_empty() || t.effort == s.effort)
}

fn matched(item: &Value, turn: &str, cid: &str) -> bool {
    item["turnId"] == turn
        && item["item"]["type"] == "userMessage"
        && item["item"]["clientId"] == cid
}

fn withdraw(root: &Path, t: &Task, qid: &str) -> bool {
    let flag = AtomicBool::new(false);
    Client::open(root, &flag, true)
        .and_then(|mut c| {
            c.call(
                "thread/queue/delete",
                json!({"threadId":t.session,"queuedSubmissionId":qid}),
                &flag,
            )
        })
        .is_ok_and(|r| r["deleted"] == true)
}

pub(super) fn deliver(
    root: &Path,
    t: &Task,
    cwd: &Path,
    prompt: &str,
    stop: &AtomicBool,
    tr: &mut trace::Trace,
) -> R<runner::Exit> {
    let busy = || trace::BUSY.to_string();
    let mut c = Client::open(root, stop, true).map_err(|_| busy())?;
    let q = c
        .call("thread/queue/list", json!({"threadId":t.session}), stop)
        .map_err(|_| busy())?;
    if !q["data"].as_array().is_some_and(Vec::is_empty) {
        return Err(busy());
    }
    let target = sessions::check(root, 0, t, cwd, stop)?;
    if !matches_model(t, &target) {
        return Err(MODEL_CONFLICT.into());
    }
    if stop.load(Ordering::Acquire) {
        return Err("已中止".into());
    }
    let cid = format!("hcue-{}", unique_id());
    tr.event("原客户端发送前复核通过")?;
    // From here on an ambiguous response must never yield an automatic retry.
    let ack = c
        .call(
            "thread/queue/add",
            json!({"threadId":t.session,"clientUserMessageId":cid,
        "input":[{"type":"text","text":prompt}]}),
            &AtomicBool::new(false),
        )
        .map_err(|_| trace::UNCERTAIN)?;
    let q = &ack["queuedSubmission"];
    if q["clientUserMessageId"] != cid {
        return Err(trace::UNCERTAIN.into());
    }
    let id = q["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(trace::UNCERTAIN)?;
    let start = Instant::now();
    let mut ours = String::new();
    let observed = (|| -> R<runner::Exit> {
        tr.queued(&cid, id)?;
        loop {
            if stop.load(Ordering::Acquire) {
                return Err(DETACHED.into());
            }
            if start.elapsed() > Duration::from_secs(2700) {
                return Err(trace::UNCERTAIN.into());
            }
            if ours.is_empty() && start.elapsed() > Duration::from_secs(45) {
                return Err(busy());
            }
            let page = c.call(
                "thread/turns/list",
                json!({"threadId":t.session,"itemsView":"notLoaded","limit":2}),
                stop,
            )?;
            let turn = &page["data"][0];
            let tid = turn["id"]
                .as_str()
                .filter(|s| sessions::valid(s))
                .ok_or(trace::UNCERTAIN)?;
            if tid != t.turn && ours.is_empty() {
                if page["data"][1]["id"] != t.turn {
                    return Err("原对话已有变化".into());
                }
                // Read only the first item of this newly observed turn. Never log its text.
                let items = c.call(
                    "thread/items/list",
                    json!({"threadId":t.session,"turnId":tid,"limit":1,"sortDirection":"asc"}),
                    stop,
                )?;
                if !items["data"][0].is_null() {
                    if !matched(&items["data"][0], tid, &cid) {
                        return Err("原对话已有变化".into());
                    }
                    ours = tid.into();
                    tr.started = true;
                    tr.observed(tid);
                    tr.event(OBSERVING)?;
                }
            }
            if !ours.is_empty() {
                if ours != tid {
                    return Err(trace::UNCERTAIN.into());
                }
                if turn["completedAt"].is_u64() {
                    return match turn["status"].as_str() {
                        Some("completed") => Ok(runner::Exit::Complete),
                        Some("failed")
                            if turn["error"]["codexErrorInfo"] == "usageLimitExceeded" =>
                        {
                            Ok(runner::Exit::Limited(String::new()))
                        }
                        _ => Err("原客户端执行未完成".into()),
                    };
                }
            }
            for _ in 0..if ours.is_empty() { 6 } else { 16 } {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    })();
    if ours.is_empty() {
        // Retry only after the server confirms it removed this exact unstarted submission.
        if !withdraw(root, t, id) {
            return Err(trace::UNCERTAIN.into());
        }
        tr.event("原客户端未接收，已撤回")?;
        if stop.load(Ordering::Acquire) {
            return Err("已中止".into());
        }
    } else if stop.load(Ordering::Acquire) {
        return Err(DETACHED.into());
    }
    observed.map_err(|e| {
        if e == "无法读取会话状态" || e == "连接中断" {
            trace::UNCERTAIN.into()
        } else {
            e
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn owner_routing_requires_matching_settings_and_message() {
        let mut t = super::super::tests::example("1");
        t.model = "test".into();
        t.effort = "high".into();
        let mut s = Session {
            model: "test".into(),
            effort: "low".into(),
            ..Default::default()
        };
        assert!(!matches_model(&t, &s));
        s.effort = "high".into();
        assert!(matches_model(&t, &s));
        let item = json!({"turnId":"A","item":{"type":"userMessage","clientId":"original"}});
        assert!(matched(&item, "A", "original"));
        assert!(!matched(&item, "B", "original"));
        assert!(!matched(&item, "A", "other"));
    }
}
