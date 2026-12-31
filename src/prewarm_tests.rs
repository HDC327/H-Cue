use super::*;
#[test] fn full_without_countdown_is_readable_but_not_schedulable(){
 let sample=r#"{"rateLimits":{"limitId":"codex","planType":"plus","primary":{"usedPercent":0,"windowDurationMins":300,"resetsAt":null},"secondary":{"usedPercent":17,"windowDurationMins":10080,"resetsAt":2000}}}"#;
 let q=parse_quota(sample).unwrap();
 assert_eq!(q.five.reset,0);
 let view=Outcome{due:0,sent:false,used:0.,week:q.week.used,reset:q.five.reset,week_reset:q.week.reset,receipt:None,early_reset:false}.to_provider_quota();
 assert_eq!(view.five_reset,None);
 #[cfg(windows)]
 assert!(crate::task::trigger(Some(view),1000).unwrap_err().contains("已满"));
 assert!(parse_quota(&sample.replace("Percent\":0","Percent\":1")).is_err());
}
#[test] fn official_primary_and_secondary_are_classified(){
 let q=parse_quota(r#"{"rateLimits":{"limitId":"codex","planType":"plus","primary":{"usedPercent":100,"windowDurationMins":300,"resetsAt":1000},"secondary":{"usedPercent":47,"windowDurationMins":10080,"resetsAt":2000}}}"#).unwrap();
 assert_eq!(q.five.used,100.0);assert_eq!(q.week.used,47.0);
 assert_eq!(decision(q,800,0),Ok(Action::Wait(1005)));
}
#[test] fn rejects_unknown_or_non_codex_quota(){
 assert!(parse_quota(r#"{"rateLimits":{"limitId":"other"}}"#).is_err());
 assert!(parse_quota(r#"{"rateLimits":{"limitId":"codex","primary":{"usedPercent":0,"windowDurationMins":300,"resetsAt":1000}}}"#).is_err());
}
fn quota(five:f64,week:f64)->Quota{Quota{five:Window{used:five,reset:20000},week:Window{used:week,reset:40000}}}
#[test] fn only_fresh_available_window_may_ping(){assert_eq!(decision(quota(0.,30.),19000,0),Ok(Action::Ping));assert_eq!(decision(quota(1.,30.),19000,0),Ok(Action::Wait(20005)));}
#[test] fn exhausted_week_blocks_ping(){assert_eq!(decision(quota(0.,100.),19000,0),Ok(Action::Wait(40005)));}
#[test] fn uncertain_or_completed_attempt_blocks_duplicate(){assert_eq!(decision(quota(0.,30.),19000,18990),Ok(Action::Wait(36990)));}
#[test] fn stale_used_window_must_not_ping(){assert!(decision(quota(100.,30.),21000,0).is_err());}
#[test] fn limited_query_retry(){assert_eq!((retry_delay(1),retry_delay(2),retry_delay(3),retry_delay(4)),(Some(60),Some(300),Some(900),Some(1800)));}
#[test] fn official_json_completion_must_be_real(){assert!(turn_completed(br#"{"type":"thread.started","thread_id":"test-id"}
{"type":"item.completed","item":{"type":"agent_message","text":"OK"}}
{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":1}}"#));assert!(!turn_completed(br#"{"type":"thread.started"}
{"type":"turn.failed"}"#));}

#[test]fn ping_receipt_contains_session_id_and_tokens(){
 let good=br#"{"type":"thread.started","thread_id":"test-id"}
{"type":"item.completed","item":{"type":"agent_message","text":"OK"}}
{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":4,"output_tokens":2}}"#;
 let r=completion(good).unwrap();assert_eq!(r.id,"test-id");assert_eq!(r.input_tokens,10);assert_eq!(r.cached_input_tokens,4);assert_eq!(r.output_tokens,2);
 assert!(completion(br#"{"type":"thread.started"}
{"type":"turn.completed","usage":{"output_tokens":2}}"#).is_none());
}
#[test]fn patrol_recovers_after_long_failure(){assert_eq!(retry_delay(4),Some(1800));assert_eq!(retry_delay(255),Some(1800));}

#[test]fn patrol_never_delays_normal_due(){assert_eq!(next_check(10000,11850),11800);assert_eq!(next_check(10000,10005),10005);assert_eq!(next_check(10000,90000),11800);}
#[test]fn early_reset_requires_new_unused_official_window(){
 let prev=quota(42.,30.);let q=Quota{five:Window{used:0.,reset:37000},week:prev.week};
 assert!(early_reset(q,19000,Some(prev)));assert!(!early_reset(q,21000,Some(prev)));assert!(!early_reset(q,19000,None));
 assert!(!early_reset(Quota{five:Window{used:1.,..q.five},..q},19000,Some(prev)));
 assert!(!early_reset(quota(0.,30.),19000,Some(prev)));
}
#[test]fn gifted_week_reset_can_confirm_early_unused_window(){
 let prev=quota(0.,30.);let q=Quota{five:Window{used:0.,reset:37000},week:Window{used:0.,reset:700000}};
 assert!(early_reset(q,19000,Some(prev)));assert!(!early_reset(Quota{week:prev.week,..q},19000,Some(prev)));
 assert!(!early_reset(q,19001,Some(q)));
}
#[test]fn special_reset_allows_single_new_window_but_not_duplicate(){
 let prev=quota(43.,30.);let q=Quota{five:Window{used:0.,reset:37000},week:prev.week};
 assert_eq!(patrol_decision(q,19000,18900,Some(prev)),Ok(Action::Ping));
 assert_eq!(patrol_decision(q,19001,19000,Some(q)),Ok(Action::Wait(37000)));
 assert_eq!(patrol_decision(q,19001,19000,None),Ok(Action::Wait(37000)));
 assert_eq!(patrol_decision(Quota{week:Window{used:100.,reset:40000},..q},19000,18900,Some(prev)),Ok(Action::Wait(40005)));
}
#[test]fn stored_observation_roundtrip_and_corruption(){let q=quota(42.,30.);let s=observation_text(q);let r=parse_observation(&s).unwrap();assert_eq!((r.five.used,r.five.reset,r.week.used,r.week.reset),(42.,20000,30.,40000));assert!(parse_observation("0 500 101 1000").is_none());assert!(parse_observation("bad").is_none());}
#[test]
fn reject_unexpected_ping_output_and_tool_events() {
    for event in [r#"{"type":"item.started","item":{"type":"tool_call"}}"#,
                  r#"{"type":"item.completed","item":{"type":"agent_message","text":"Not OK"}}"#,
                  r#"{"type":"item.completed","item":{"type":"unknown_tool"}}"#] {
        let line=format!("{}\n{}\n{}\n{}",r#"{"type":"thread.started","thread_id":"id"}"#,event,
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"OK"}}"#,
            r#"{"type":"turn.completed","usage":{"output_tokens":5}}"#);
        assert!(completion(line.as_bytes()).is_none(),"{event}");
    }
}

#[test]
#[ignore="Signed-in CLI, one isolated real read-only prewarm"]
fn live_codex_ping(){
 let root=std::env::temp_dir().join(format!("hcue-check-{}",crate::unique_id()));
 fs::create_dir(&root).unwrap();
 let r=ping(&executable().unwrap(),&root,&AtomicBool::new(false)).unwrap();
 println!("Codex real ping OK; no tools; input={} cached={} output={}",r.input_tokens,r.cached_input_tokens,r.output_tokens);
 fs::remove_dir_all(root).unwrap();
}
