//! Codex quota prewarm: official CLI only, no credential or session-log IO.
use crate::{atomic, quota::{self, ProviderQuota}, R};
use serde_json::Value;
use std::{fs,io::{BufRead,BufReader,Write},path::{Path,PathBuf},process::{Child,Command,Stdio},sync::{mpsc,atomic::{AtomicBool,Ordering}},thread,time::{Duration,Instant,SystemTime,UNIX_EPOCH}};

const WINDOW:u64=5*3600;
const NO_WINDOW:u64=5;
const PATROL:u64=30*60;
const PING_MODEL:&str="gpt-6-luna";
#[derive(Clone,Copy,Debug,PartialEq,Eq)] pub enum Light { Off, Connected, Error }
#[derive(Clone,Copy,Debug)] struct Window { used:f64, reset:u64 }
#[derive(Clone,Copy,Debug)] struct Quota { five:Window, week:Window }
#[derive(Debug,PartialEq,Eq)] enum Action { Wait(u64), Ping }

fn parse_quota(raw:&str)->R<Quota>{
    let data:Value=serde_json::from_str(raw).map_err(|_|"额度 JSON 无效")?;
    let r=&data["rateLimits"];
    if r["limitId"].as_str()!=Some("codex") || r["planType"].as_str().is_none(){return Err("不是已登录的 Codex 额度".into())}
    let mut five=None; let mut week=None;
    for field in ["primary","secondary"]{
        let w=&r[field];
        let Some(used)=w["usedPercent"].as_f64().filter(|v|(0.0..=100.0).contains(v)) else {continue};
        // An unused subscription can report no countdown. Never invent a future reset.
        let reset=match w["resetsAt"].as_u64(){
            Some(t) if t>0=>t,
            _ if used==0. && w["resetsAt"].is_null()=>0,
            _=>continue,
        };
        let window=Window{used,reset};
        match w["windowDurationMins"].as_u64(){Some(300)=>five=Some(window),Some(10080)=>week=Some(window),_=>{}}
    }
    Ok(Quota{five:five.ok_or("未找到 5 小时额度")?,week:week.ok_or("未找到周额度")?})
}
fn decision(q:Quota,now:u64,last:u64)->R<Action>{
    if q.week.used>=100. {
        if q.week.reset<=now{return Err("周额度数据过期".into())}
        return Ok(Action::Wait(q.week.reset.saturating_add(NO_WINDOW)))
    }
    if q.five.used>0. {
        if q.five.reset<=now{return Err("5 小时额度数据过期".into())}
        return Ok(Action::Wait(q.five.reset.saturating_add(NO_WINDOW)))
    }
    if last!=0 && last.saturating_add(WINDOW)>now{return Ok(Action::Wait(last.saturating_add(WINDOW)))}
    Ok(Action::Ping)
}
fn next_check(at:u64,due:u64)->u64{due.min(at.saturating_add(PATROL))}
fn early_reset(q:Quota,at:u64,previous:Option<Quota>)->bool{
    let Some(old)=previous else{return false};
    // A new official window before the old deadline, with replenishment evidence.
    // Timestamp moves alone and rounded zero usage do not lift the duplicate guard.
    q.five.used==0. && old.five.reset>at && q.five.reset>old.five.reset.saturating_add(60)
        && q.five.reset<=at.saturating_add(WINDOW+120)
        && (old.five.used>0. || (old.week.used>0. && q.week.used==0. && q.week.reset>old.week.reset.saturating_add(60)))
}
fn patrol_decision(q:Quota,at:u64,last:u64,previous:Option<Quota>)->R<Action>{
    decision(q,at,if early_reset(q,at,previous){0}else{last})
}
fn observation_text(q:Quota)->String{format!("{} {} {} {}",q.five.used,q.five.reset,q.week.used,q.week.reset)}
fn parse_observation(s:&str)->Option<Quota>{
    let mut p=s.split_whitespace();
    let five=Window{used:p.next()?.parse().ok()?,reset:p.next()?.parse().ok()?};
    let week=Window{used:p.next()?.parse().ok()?,reset:p.next()?.parse().ok()?};
    if p.next().is_some() || !(0.0..=100.0).contains(&five.used) || !(0.0..=100.0).contains(&week.used) || five.reset==0 || week.reset==0{return None}
    Some(Quota{five,week})
}
pub fn retry_delay(failures:u8)->Option<u64>{match failures{1=>Some(60),2=>Some(300),3=>Some(900),_=>Some(PATROL)}}
pub fn now()->u64{SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()}
pub fn enabled(root:&Path)->bool{fs::read_to_string(root.join("prewarm-enabled.txt")).is_ok_and(|s|s.trim()=="1")}
pub fn save_enabled(root:&Path,on:bool)->R<()>{atomic(&root.join("prewarm-enabled.txt"),if on{"1"}else{"0"})}
fn last_attempt(root:&Path)->R<u64>{
    match fs::read_to_string(root.join("prewarm-last.txt")){
        Ok(s)=>s.trim().parse().map_err(|_|"预热记录无效，停止自动请求".into()),
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>Ok(0),
        Err(_)=>Err("无法读取预热记录".into())
    }
}
#[cfg(windows)]
pub(crate) fn executable()->R<PathBuf>{
    // npm official Windows distribution and standalone CLI. Never run a shell shim.
    for base in std::env::var_os("APPDATA").into_iter().map(PathBuf::from){
        let p=base.join("npm/node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin/codex.exe");
        if p.is_file(){return Ok(p)}
        let p=base.join("npm/node_modules/@openai/codex/node_modules/@openai/codex-win32-arm64/vendor/aarch64-pc-windows-msvc/bin/codex.exe");
        if p.is_file(){return Ok(p)}
    }
    if let Some(paths)=std::env::var_os("PATH"){for p in std::env::split_paths(&paths){let exe=p.join("codex.exe");if exe.is_file(){return Ok(exe)}}}
    Err("未找到官方 Codex CLI".into())
}
#[cfg(not(windows))]
pub(crate) fn executable()->R<PathBuf>{
    if let Some(custom)=std::env::var_os("HCUE_CODEX_BIN"){
        let p=PathBuf::from(custom);
        if crate::is_executable_file(&p){return Ok(p)}
    }
    if let Some(paths)=std::env::var_os("PATH"){
        for p in std::env::split_paths(&paths){
            let exe=p.join("codex");
            if crate::is_executable_file(&exe){return Ok(exe)}
        }
    }
    let mut fallbacks=vec![
        PathBuf::from("/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex"),
        PathBuf::from("/usr/local/bin/codex"),
        PathBuf::from("/opt/homebrew/bin/codex"),
    ];
    if let Some(home)=std::env::var_os("HOME"){
        let h=PathBuf::from(home);
        fallbacks.push(h.join(".local/bin/codex"));
        fallbacks.push(h.join(".npm-global/bin/codex"));
        fallbacks.push(h.join(".volta/bin/codex"));
    }
    for p in fallbacks{if crate::is_executable_file(&p){return Ok(p)}}
    Err("未找到官方 Codex CLI".into())
}
pub fn executable_path()->R<PathBuf>{executable()}
#[cfg(windows)]
fn is_reserved()->bool{crate::task::reserved(0)}
#[cfg(not(windows))]
fn is_reserved()->bool{false}
pub(crate) struct OwnedChild(pub(crate) Child);
impl Drop for OwnedChild{fn drop(&mut self){if self.0.try_wait().ok().flatten().is_none(){let _=self.0.kill();let _=self.0.wait();}}}
pub(crate) fn spawn(exe:&Path,root:&Path,args:&[&str])->R<OwnedChild>{
    let mut cmd=Command::new(exe);
    cmd.args(args).current_dir(root)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    crate::hide_console(&mut cmd);
    crate::proxy::apply_child_env(&mut cmd);
    let child=cmd.spawn().map_err(|_|"官方 Codex 进程无法启动")?;
    Ok(OwnedChild(child))
}
pub(crate) fn lines(child:&mut OwnedChild)->R<mpsc::Receiver<String>>{
    let out=child.0.stdout.take().ok_or("Codex 无输出")?;
    let(tx,rx)=mpsc::channel();
    thread::spawn(move||{for l in BufReader::new(out).lines().map_while(Result::ok){if tx.send(l).is_err(){break}}});
    Ok(rx)
}
pub(crate) fn reply(tx:&mpsc::Receiver<String>,id:u64,stop:&AtomicBool)->R<Value>{
    let start=Instant::now();
    while start.elapsed()<Duration::from_secs(30)&&!stop.load(Ordering::Acquire){
        match tx.recv_timeout(Duration::from_millis(200)){
            Ok(line)=>{
                if let Ok(v)=serde_json::from_str::<Value>(&line){if v["id"].as_u64()==Some(id){
                    if !v["error"].is_null(){return Err(format!("额度接口错误 {}",v["error"]["code"].as_i64().unwrap_or(0)))}
                    return v.get("result").cloned().ok_or("无额度结果".into())
                }}
            }
            Err(mpsc::RecvTimeoutError::Disconnected)=>return Err("Codex 连接中断".into()),
            Err(mpsc::RecvTimeoutError::Timeout)=>{}
        }
    }
    Err("Codex 查询已取消或超时".into())
}
fn query(exe:&Path,root:&Path,stop:&AtomicBool)->R<Quota>{
    let mut child=spawn(exe,root,&["app-server","--listen","stdio://"])?;
    let rx=lines(&mut child)?;
    let mut input=child.0.stdin.take().ok_or("Codex 无输入")?;
    writeln!(input,"{}",r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"promptbox_prewarm","title":"PromptBox","version":"1.0.2"}}}"#).map_err(|_|"初始化失败")?;
    input.flush().map_err(|_|"初始化失败")?;reply(&rx,1,stop)?;
    writeln!(input,"{}\n{}",r#"{"method":"initialized"}"#,r#"{"id":2,"method":"account/rateLimits/read","params":{}}"#).map_err(|_|"额度查询失败")?;
    input.flush().map_err(|_|"额度查询失败")?;
    let value=reply(&rx,2,stop)?;drop(input);
    parse_quota(&value.to_string())
}
#[derive(Debug)]pub struct Completion{pub id:String,pub input_tokens:u64,pub cached_input_tokens:u64,pub output_tokens:u64}
fn completion(bytes:&[u8])->Option<Completion>{
    let mut id=None;
    let mut ok=false;
    let mut receipt=None;
    for line in bytes.split(|c|*c==b'\n').filter(|l|!l.is_empty()){
        let v:Value=serde_json::from_slice(line).ok()?;
        if receipt.is_some(){return None}
        match v["type"].as_str()?{
            "thread.started" if id.is_none()=>{
                id=Some(v["thread_id"].as_str().filter(|s|!s.is_empty()&&s.len()<=128&&s.chars().all(|c|c.is_ascii_alphanumeric()||c=='-'))?.to_owned());
            }
            "turn.started" if id.is_some()=>{}
            "item.completed" if v["item"]["type"]=="agent_message" && !ok && id.is_some()=>{
                if v["item"]["text"].as_str()?.trim()!="OK"{return None}
                ok=true;
            }
            "item.completed" if v["item"]["type"]=="error" && v["item"]["severity"]=="warning"=>{}
            "turn.completed" if ok=>{
                let u=&v["usage"];
                receipt=Some(Completion{id:id.take()?,input_tokens:u["input_tokens"].as_u64()?,
                    cached_input_tokens:u["cached_input_tokens"].as_u64().unwrap_or(0),
                    output_tokens:u["output_tokens"].as_u64().filter(|v|*v>0)?});
            }
            _=>return None,
        }
    }
    receipt
}
#[cfg(test)]fn turn_completed(bytes:&[u8])->bool{completion(bytes).is_some()}
fn ping(exe:&Path,root:&Path,stop:&AtomicBool)->R<Completion>{
    let instructions=root.join("ping.md");
    atomic(&instructions,"Reply OK only. No tools. No actions.")?;
    let file=format!("model_instructions_file={}",serde_json::to_string(&instructions).map_err(|_|"预热路径无效")?);
    let mut child=spawn(exe,root,&["exec","--ephemeral","--json","--skip-git-repo-check","--ignore-user-config","--ignore-rules",
        "--sandbox","read-only","-m",PING_MODEL,"-c","model_reasoning_effort=\"low\"","-c",&file,
        "-c","project_doc_max_bytes=0","-c","web_search=\"disabled\"",
        "--disable","plugins","--disable","apps","--disable","shell_tool","--disable","multi_agent",
        "--disable","computer_use","--disable","unified_exec","--disable","code_mode","--disable","sleep_tool","Reply OK only."])?;
    drop(child.0.stdin.take());
    let rx=lines(&mut child)?;let start=Instant::now();let mut bytes=Vec::new();
    while start.elapsed()<Duration::from_secs(120)&&!stop.load(Ordering::Acquire){
        match rx.recv_timeout(Duration::from_millis(200)){
            Ok(l)=>{if bytes.len()+l.len()>1024*1024{return Err("预热输出超限".into())}bytes.extend_from_slice(l.as_bytes());bytes.push(b'\n');},
            Err(mpsc::RecvTimeoutError::Timeout)=>{},
            Err(mpsc::RecvTimeoutError::Disconnected)=>{
                while start.elapsed()<Duration::from_secs(120)&&!stop.load(Ordering::Acquire){
                    if let Some(s)=child.0.try_wait().map_err(|_|"预热进程状态异常")?{
                        return if s.success(){completion(&bytes).ok_or("预热未获得有效完成回执".into())}else{Err("预热执行失败".into())}
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                break
            }
        }
    }
    Err("预热已取消或超时".into())
}
#[derive(Debug)]pub struct Outcome{pub due:u64,pub sent:bool,pub used:f64,pub week:f64,pub reset:u64,pub week_reset:u64,pub receipt:Option<Completion>,pub early_reset:bool}
impl Outcome {
    pub fn to_provider_quota(&self) -> ProviderQuota {
        ProviderQuota {
            five_pct: quota::codex_remaining_pct(self.used),
            five_reset: (self.reset>0).then_some(self.reset),
            week_pct: quota::codex_remaining_pct(self.week),
            week_reset: (self.week_reset>0).then_some(self.week_reset),
        }
    }
}
pub fn query_snapshot(root:&Path,stop:&AtomicBool)->R<ProviderQuota>{
    let exe=executable()?;
    let work=root.join("prewarm-work");let _=fs::create_dir_all(&work);
    let q=query(&exe,&work,stop)?;
    Ok(ProviderQuota{
        five_pct:quota::codex_remaining_pct(q.five.used),
        five_reset:(q.five.reset>0).then_some(q.five.reset),
        week_pct:quota::codex_remaining_pct(q.week.used),
        week_reset:(q.week.reset>0).then_some(q.week.reset),
    })
}
pub fn probe(root:&Path)->R<Outcome>{
    let exe=executable()?;let stop=AtomicBool::new(false);let q=query(&exe,root,&stop)?;
    Ok(Outcome{due:0,sent:false,used:q.five.used,week:q.week.used,reset:q.five.reset,week_reset:q.week.reset,receipt:None,early_reset:false})
}
pub fn ping_once(work:&Path,stop:&AtomicBool)->R<Completion>{
    let exe=executable()?;
    fs::create_dir_all(work).map_err(|_|"无法建立预热测试目录")?;
    ping(&exe,work,stop)
}
pub fn run(root:&Path,stop:&AtomicBool)->R<Outcome>{
    let exe=executable()?;
    let work=root.join("prewarm-work");fs::create_dir_all(&work).map_err(|_|"无法建立独立预热目录")?;
    let q=query(&exe,&work,stop)?;let at=now();let last=last_attempt(root)?;
    if stop.load(Ordering::Acquire){return Err("已关闭预热".into())}
        let observation=root.join("prewarm-observed.txt");
    let old=fs::read_to_string(&observation).ok();
    let previous=old.as_deref().and_then(parse_observation);
    let special=early_reset(q,at,previous);
    let action=patrol_decision(q,at,last,previous)?;
    // Consume the observed transition before any request; an uncertain attempt remains guarded.
    let snapshot=observation_text(q);
    if old.as_deref()!=Some(snapshot.as_str()){atomic(&observation,&snapshot)?;}
    let (due,receipt)=match action{
        Action::Wait(t)=>(t,None),
        Action::Ping if is_reserved()=>(at+60,None),
        Action::Ping=>{
            // Persist the attempt before sending. An ambiguous completion never causes a duplicate.
            atomic(&root.join("prewarm-last.txt"),&at.to_string())?;
            if stop.load(Ordering::Acquire){return Err("已关闭预热".into())}
            let receipt=ping(&exe,&work,stop)?;
            (at.saturating_add(WINDOW).saturating_add(NO_WINDOW),Some(receipt))
        }
    };
    Ok(Outcome{due:next_check(at,due),sent:receipt.is_some(),used:q.five.used,week:q.week.used,reset:q.five.reset,week_reset:q.week.reset,receipt,early_reset:special})
}
#[cfg(test)]mod tests{include!("prewarm_tests.rs");}
