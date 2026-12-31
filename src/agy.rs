//! Official Antigravity CLI; independent subscription pools, no extra-credit spending.
use crate::{atomic, prewarm, quota::{self, ProviderQuota}, R};
use serde_json::Value;
use std::{fs,io::{BufRead,BufReader},path::{Path,PathBuf},process::{Child,Command,Stdio},sync::{mpsc,atomic::{AtomicBool,Ordering}},thread,time::{Duration,Instant}};
const PATROL:u64=1800;
const WINDOW:u64=18000;
pub(crate) const MODELS:[&str;2]=["gemini-helium-low","claude-sonnet-5-5-low"];
pub const NAMES:[&str;2]=["Gemini","Claude"];
const IDS:[(&str,&str);2]=[("gemini-5h","gemini-weekly"),("3p-5h","3p-weekly")];
const SETTINGS:&str=r#"{"useG1Credits":false,"modelProvider":"","disableSlashCommands":true,"permissions":{"deny":["command(*)","read_file(*)","write_file(*)","mcp(*)","read_url(*)","execute_url(*)","download_url(*)"]}}"#;
const PING_AGENT_NAME:&str="ping-min";
const PING_AGENT_MD:&str="---\nname: ping-min\ndescription: Minimal ping responder\nmainAgent: true\nexcludeDefaultComponents: true\ninheritCustomizations: false\ninheritMcp: false\ntools: []\nskills: []\nrules: []\nplugins: []\nmcpServers: []\n---\nReply OK only.\n";
#[derive(Clone,Copy,Debug,PartialEq)]struct Bucket{left:f64,reset:Option<u64>}
#[derive(Clone,Copy,Debug,PartialEq)]struct Pool{five:Bucket,week:Bucket}
fn utc(s:&str)->Option<u64>{
 let b=s.as_bytes();
 if b.len()!=20||b[4]!=b'-'||b[7]!=b'-'||b[10]!=b'T'||b[13]!=b':'||b[16]!=b':'||b[19]!=b'Z'||!b.iter().enumerate().all(|(i,c)|[4,7,10,13,16,19].contains(&i)||c.is_ascii_digit()){return None}
 let y:u64=s[..4].parse().ok()?;let m:usize=s[5..7].parse().ok()?;let d:u64=s[8..10].parse().ok()?;let h:u64=s[11..13].parse().ok()?;let min:u64=s[14..16].parse().ok()?;let sec:u64=s[17..19].parse().ok()?;
 let leap=|y:u64|y%4==0&&(y%100!=0||y%400==0);let months=[31,if leap(y){29}else{28},31,30,31,30,31,31,30,31,30,31];
 if !(1970..=2100).contains(&y)||!(1..=12).contains(&m)||d<1||d>months[m-1]||h>23||min>59||sec>59{return None}
 let days=(1970..y).map(|n|if leap(n){366}else{365}).sum::<u64>()+months[..m-1].iter().sum::<u64>()+d-1;
 Some(days*86400+h*3600+min*60+sec)
}
fn bucket(v:&Value,window:&str)->Option<Bucket>{
 if v["window"].as_str()!=Some(window){return None}
 let left=v["remaining_fraction"].as_f64().filter(|n|(0.0..=1.0).contains(n))?;
 let reset=match v.get("reset_time"){None|Some(Value::Null)=>None,Some(v)=>Some(utc(v.as_str()?)?)};
 if left<1.&&reset.is_none(){return None}
 Some(Bucket{left,reset})
}
fn parse(raw:&str)->R<[Option<Pool>;2]>{
 let v:Value=serde_json::from_str(raw).map_err(|_|"AGY 额度 JSON 无效")?;
 if v["status"].as_str()!=Some("SUCCESS")||v["command"]["name"].as_str()!=Some("usage"){return Err("AGY 额度查询未成功".into())}
 let groups=v["command"]["data"]["groups"].as_array().ok_or("AGY 未返回订阅额度组")?;
 let mut result=[None,None];
 for (i,(f,w)) in IDS.iter().enumerate(){
   for g in groups{
    let Some(b)=g["buckets"].as_array() else{continue};
    let five=b.iter().find(|v|v["id"].as_str()==Some(f)).and_then(|v|bucket(v,"5h"));
    let week=b.iter().find(|v|v["id"].as_str()==Some(w)).and_then(|v|bucket(v,"weekly"));
    if let (Some(five),Some(week))=(five,week){result[i]=Some(Pool{five,week});break}
   }
 }
 Ok(result)
}
fn decide(q:Pool,now:u64,last:u64,old:Option<Pool>)->Option<u64>{
 if q.week.left==0.{return q.week.reset.filter(|t|*t>now).map(|t|t+5)} if q.week.left<1.&&q.week.reset.is_none_or(|t|t<=now){return None}
 if q.five.left<1.{return q.five.reset.filter(|t|*t>now).map(|t|t+5)}
 let early=old.is_some_and(|o| o.five.left<1.&&o.five.reset.is_some_and(|t|t>now)
  && q.five.reset.is_none_or(|t|t>o.five.reset.unwrap()+60&&t<=now+WINDOW+120));
 if !early&&last!=0&&last.saturating_add(WINDOW)>now{return Some(last.saturating_add(WINDOW))}
 Some(now)
}
fn encode(p:Pool)->String{format!("{} {} {} {}",p.five.left,p.five.reset.unwrap_or(0),p.week.left,p.week.reset.unwrap_or(0))}
fn decode(s:&str)->Option<Pool>{
 let mut it=s.split_whitespace();let mut get=||{
 let left:f64=it.next()?.parse().ok()?;let t:u64=it.next()?.parse().ok()?;
 if !(0.0..=1.0).contains(&left)||left<1.&&t==0{return None}
 Some(Bucket{left,reset:if t==0{None}else{Some(t)}})};
 let p=Pool{five:get()?,week:get()?};if it.next().is_some(){None}else{Some(p)}
}
#[derive(Clone,Debug,PartialEq,Eq)]
pub struct Receipt{pub id:String,pub input_tokens:u64,pub cache_read_tokens:u64,pub output_tokens:u64,pub thinking_tokens:u64}
fn receipt(v:&Value)->Option<Receipt>{
 if v["status"].as_str()!=Some("SUCCESS")||v["num_turns"].as_u64()!=Some(1)||v["response"].as_str()?.trim()!="OK"{return None}
 let id=v["conversation_id"].as_str().filter(|s|!s.is_empty()&&s.len()<128&&s.chars().all(|c|c.is_ascii_alphanumeric()||c=='-'))?;
 let u=&v["usage"];
 Some(Receipt{
  id:id.to_string(),
  input_tokens:u["input_tokens"].as_u64().unwrap_or(0),
  cache_read_tokens:u["cache_read_tokens"].as_u64().unwrap_or(0),
  output_tokens:u["output_tokens"].as_u64().filter(|n|*n>0)?,
  thinking_tokens:u["thinking_tokens"].as_u64().unwrap_or(0),
 })
}
#[cfg(windows)]
pub(crate) fn executable()->R<PathBuf>{
 if let Some(base)=std::env::var_os("LOCALAPPDATA"){let p=PathBuf::from(base).join("agy/bin/agy.exe");if p.is_file(){return Ok(p)}}
 if let Some(paths)=std::env::var_os("PATH"){for p in std::env::split_paths(&paths){let exe=p.join("agy.exe");if exe.is_file(){return Ok(exe)}}}
 Err("未找到 Antigravity 官方 CLI".into())
}
#[cfg(not(windows))]
pub(crate) fn executable()->R<PathBuf>{
 if let Some(custom)=std::env::var_os("HCUE_AGY_BIN"){
  let p=PathBuf::from(custom);
  if crate::is_executable_file(&p){return Ok(p)}
 }
 if let Some(paths)=std::env::var_os("PATH"){
  for p in std::env::split_paths(&paths){
   let exe=p.join("agy");
   if crate::is_executable_file(&exe){return Ok(exe)}
  }
 }
 let mut fallbacks=Vec::new();
 if let Some(home)=std::env::var_os("HOME"){
  let h=PathBuf::from(home);
  fallbacks.push(h.join(".local/bin/agy"));
  fallbacks.push(h.join(".agy/bin/agy"));
 }
 fallbacks.push(PathBuf::from("/usr/local/bin/agy"));
 fallbacks.push(PathBuf::from("/opt/homebrew/bin/agy"));
 for p in fallbacks{if crate::is_executable_file(&p){return Ok(p)}}
 Err("未找到 Antigravity 官方 CLI".into())
}
pub fn executable_path()->R<PathBuf>{executable()}
#[cfg(windows)]
fn is_reserved(pool:usize)->bool{crate::task::reserved(pool)}
#[cfg(not(windows))]
fn is_reserved(_pool:usize)->bool{false}
struct Owned(Child);
impl Drop for Owned{fn drop(&mut self){if self.0.try_wait().ok().flatten().is_none(){let _=self.0.kill();let _=self.0.wait();}}}
pub(crate) fn cli(exe:&Path,work:&Path,args:&[&str],timeout:u64,stop:&AtomicBool,stream:bool)->R<String>{
 if stop.load(Ordering::Acquire){return Err("已取消".into())}
 let mut cmd=Command::new(exe);
 cmd.args(args).current_dir(work).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
 crate::hide_console(&mut cmd);
 crate::proxy::apply_child_env(&mut cmd);
 let mut child=Owned(cmd.spawn().map_err(|_|"AGY 无法启动")?);
 let (tx,rx)=mpsc::channel();let out=child.0.stdout.take().ok_or("AGY 无输出")?;
 thread::spawn(move||{for l in BufReader::new(out).lines().map_while(Result::ok){if tx.send(l).is_err(){break}}});
 let start=Instant::now();let mut output=String::new();let mut done=false;
 while start.elapsed()<Duration::from_secs(timeout)&&!stop.load(Ordering::Acquire){
   if done{if let Some(s)=child.0.try_wait().map_err(|_|"AGY 进程状态异常")?{return if s.success(){Ok(output)}else{Err(format!("AGY 退出码 {}",s.code().unwrap_or(-1)))}}thread::sleep(Duration::from_millis(50));continue}
   match rx.recv_timeout(Duration::from_millis(200)){
    Ok(l)=>{if output.len()+l.len()>1024*1024{return Err("AGY 输出超限".into())}
     if stream{let v:Value=serde_json::from_str(&l).map_err(|_|"AGY 回执无效")?;if v["event"].as_str()==Some("step_update")&&v["step_update"]["step_type"].as_str()==Some("tool"){return Err("预热出现工具调用，已中止".into())}}
     output.push_str(&l);output.push('\n');}
    Err(mpsc::RecvTimeoutError::Timeout)=>{},Err(mpsc::RecvTimeoutError::Disconnected)=>done=true
   }
 }
 Err("AGY 查询或请求超时/取消".into())
}
fn write_if_changed(path:&Path,contents:&str)->R<()>{
 if fs::read_to_string(path).ok().as_deref()==Some(contents){return Ok(())}
 atomic(path,contents)
}
fn prepare_ping_files(work:&Path)->R<PathBuf>{
 let agent_dir=work.join(".agents").join("agents");
 fs::create_dir_all(&agent_dir).map_err(|_|"无法创建 AGY 预热代理目录")?;
 write_if_changed(&agent_dir.join("ping-min.md"),PING_AGENT_MD)?;
 let settings_path=work.join("ping-settings.json");
 write_if_changed(&settings_path,SETTINGS)?;
 Ok(settings_path)
}
fn ping(exe:&Path,work:&Path,i:usize,stop:&AtomicBool)->R<Receipt>{
 let settings_path=prepare_ping_files(work)?;
 let settings_str=settings_path.to_str().ok_or("AGY 配置路径无效")?;
 let raw=cli(exe,work,&["-p","Reply OK only.","--agent",PING_AGENT_NAME,"--model",MODELS[i],"--disable-slash-commands","--output-format","stream-json","--print-timeout","90s","--settings",settings_str],120,stop,true)?;
 let mut init=false;let mut result=None;
 for l in raw.lines(){let v:Value=serde_json::from_str(l).map_err(|_|"AGY 回执异常")?;
 match v["event"].as_str(){Some("init") if v["init"]["model"].as_str()==Some(MODELS[i])&&v["init"]["permission_mode"].as_str()==Some("request-review")&&v["init"]["agent"].as_str()==Some(PING_AGENT_NAME)=>init=true,
 Some("result") if result.is_none()=>result=receipt(&v["result"]),Some("result")=>return Err("AGY 重复回执".into()),_=>{}}}
 if init{result.ok_or("AGY 无有效完成回执".into())}else{Err("AGY 模型、代理或权限不符".into())}
}
fn read_last(path:&Path)->R<u64>{match fs::read_to_string(path){Ok(s)=>s.trim().parse().map_err(|_|"AGY 去重记录无效".into()),Err(e) if e.kind()==std::io::ErrorKind::NotFound=>Ok(0),Err(_)=>Err("AGY 去重记录不可读".into())}}
pub fn enabled(root:&Path)->u8{fs::read_to_string(root.join("agy-enabled.txt")).ok().and_then(|s|s.trim().parse::<u8>().ok()).filter(|n|*n<=3).unwrap_or(0)}
pub fn save_enabled(root:&Path,mask:u8)->R<()>{atomic(&root.join("agy-enabled.txt"),&(mask&3).to_string())}
#[derive(Debug)]pub struct Outcome{pub due:u64,pub left:f64,pub week:f64,pub reset:Option<u64>,pub week_reset:Option<u64>,pub receipt:Option<Receipt>}
impl Outcome {
 pub fn to_provider_quota(&self) -> ProviderQuota {
  ProviderQuota {
   five_pct: quota::agy_remaining_pct(self.left),
   five_reset: self.reset,
   week_pct: quota::agy_remaining_pct(self.week),
   week_reset: self.week_reset,
  }
 }
}
pub type Results=Vec<(usize,R<Outcome>)>;
fn query(exe:&Path,work:&Path,stop:&AtomicBool)->R<[Option<Pool>;2]>{parse(&cli(exe,work,&["usage","--json"],45,stop,false)?)}
pub fn query_snapshot(root:&Path,stop:&AtomicBool)->R<[Option<ProviderQuota>;2]>{
 let exe=executable()?;
 let work=root.join("prewarm-agy-work");let _=fs::create_dir_all(&work);
 let pools=query(&exe,&work,stop)?;
 Ok(pools.map(|op|op.map(|p|ProviderQuota{
  five_pct:quota::agy_remaining_pct(p.five.left),
  five_reset:p.five.reset,
  week_pct:quota::agy_remaining_pct(p.week.left),
  week_reset:p.week.reset,
 })))
}
pub fn probe(root:&Path)->R<String>{
 let exe=executable()?;let q=query(&exe,root,&AtomicBool::new(false))?; if q.iter().any(|p|p.is_none()){return Err("AGY 未返回完整双额度池".into())}
 Ok(q.iter().enumerate().map(|(i,p)|match p{Some(p)=>format!("{} 5h={:.3}% week={:.3}% reset={:?}",NAMES[i],p.five.left*100.,p.week.left*100.,p.five.reset),None=>format!("{} unavailable",NAMES[i])}).collect::<Vec<_>>().join("; "))
}
pub fn ping_once(work:&Path,pool_idx:usize,stop:&AtomicBool)->R<Receipt>{
 if pool_idx>=MODELS.len(){return Err("无效的 AGY 额度池索引".into())}
 let exe=executable()?;
 fs::create_dir_all(work).map_err(|_|"无法创建 AGY 预热测试目录")?;
 ping(&exe,work,pool_idx,stop)
}
fn run_one(root:&Path,work:&Path,exe:&Path,i:usize,q:Pool,stop:&AtomicBool)->R<Outcome>{
 let at=prewarm::now();
 let state=root.join(format!("agy-{}-observed.txt",i));let last=root.join(format!("agy-{}-last.txt",i));
 let old=fs::read_to_string(&state).ok().and_then(|s|decode(&s));
 let previous=read_last(&last)?;
 let due=decide(q,at,previous,old).ok_or("AGY 额度时间缺失或过期")?;
 if old!=Some(q){atomic(&state,&encode(q))?}
 let due=if due<=at && is_reserved(i+1){at+60}else{due};
 let receipt=if due<=at{
  if stop.load(Ordering::Acquire){return Err("已关闭预热".into())}
  atomic(&last,&at.to_string())?; // persist before sending; uncertain response cannot resend
  Some(ping(exe,work,i,stop)?)
 }else{None};
 Ok(Outcome{due:if receipt.is_some(){at+PATROL}else{due.min(at+PATROL)},left:q.five.left,week:q.week.left,reset:q.five.reset,week_reset:q.week.reset,receipt})
}
pub fn run(root:&Path,mask:u8,stop:&AtomicBool)->Results{
 let work=root.join("prewarm-agy-work");
 let result=executable().and_then(|exe|{fs::create_dir_all(&work).map_err(|_|"无法创建 AGY 独立目录")?;query(&exe,&work,stop).map(|q|(exe,q))});
 (0..2).filter(|i|mask&(1<<i)!=0).map(|i|{
 let v=match &result{Ok((exe,q))=>q[i].ok_or_else(||"AGY 未返回此额度池".to_string()).and_then(|q|run_one(root,&work,exe,i,q,stop)),Err(e)=>Err(e.clone())};(i,v)
 }).collect()
}


#[cfg(test)]
mod tests {
 use super::*;
 fn q(f:f64,w:f64,t:Option<u64>)->Pool{Pool{five:Bucket{left:f,reset:t},week:Bucket{left:w,reset:Some(2_000_000_000)}}}
 #[test] fn timestamp_matches_actual(){assert_eq!(utc("2026-12-27T13:28:19Z"),Some(1798378099));assert_eq!(utc("2026-02-30T12:00:00Z"),None);}
 #[test] fn parse_independent_pools(){
 let raw=r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"buckets":[{"id":"gemini-weekly","window":"weekly","remaining_fraction":0.99,"reset_time":"2027-01-03T08:28:19Z"},{"id":"gemini-5h","window":"5h","remaining_fraction":0.5,"reset_time":"2026-12-27T13:28:19Z"}]},{"buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":1},{"id":"3p-5h","window":"5h","remaining_fraction":1}]}]}}}"#;
 let p=parse(raw).unwrap();assert_eq!(p[0].unwrap().five.left,0.5);assert_eq!(p[1].unwrap().five.reset,None);
 assert!(parse(&raw.replace("\"SUCCESS\"","\"ERROR\"")).is_err());
 assert!(parse(&raw.replace("0.5","2")).unwrap()[0].is_none());
 }
 #[test] fn fresh_and_duplicate(){assert_eq!(decide(q(1.,1.,None),100000,0,None),Some(100000));assert_eq!(decide(q(1.,1.,None),100000,99999,None),Some(117999));}
 #[test] fn used_waits_for_its_own_reset(){assert_eq!(decide(q(0.8,0.9,Some(101000)),100000,0,None),Some(101005));}
 #[test] fn weekly_empty_never_pings(){assert_eq!(decide(q(1.,0.,None),100000,0,None),Some(2000000005));}
 #[test] fn expired_or_missing_nonfresh_fails_closed(){assert_eq!(decide(q(0.8,0.9,None),100000,0,None),None);assert_eq!(decide(q(0.8,0.9,Some(99999)),100000,0,None),None);}
 #[test] fn special_refill_requires_actual_previous_usage(){let old=q(0.5,0.9,Some(101000));assert_eq!(decide(q(1.,1.,Some(118000)),100000,99999,Some(old)),Some(100000));assert_eq!(decide(q(1.,1.,Some(118000)),100000,99999,Some(q(1.,1.,Some(101000)))),Some(117999));}
 #[test] fn bad_receipt_rejected(){let good=serde_json::json!({"conversation_id":"abc-1","status":"SUCCESS","response":"OK\n","num_turns":1,"usage":{"input_tokens":547,"cache_read_tokens":12,"output_tokens":4,"thinking_tokens":2}});assert_eq!(receipt(&good),Some(Receipt{id:"abc-1".to_string(),input_tokens:547,cache_read_tokens:12,output_tokens:4,thinking_tokens:2}));let mut bad=good.clone();bad["status"]="ERROR".into();assert!(receipt(&bad).is_none());bad=good;bad["usage"]["output_tokens"]=0.into();assert!(receipt(&bad).is_none());}
 #[test] fn ping_files_written_and_idempotent(){
  let dir=std::env::temp_dir().join(format!("hcue-agy-test-{}",crate::unique_id()));
  let p=prepare_ping_files(&dir).unwrap();
  assert!(dir.join(".agents").join("agents").join("ping-min.md").is_file());
  assert_eq!(fs::read_to_string(&p).unwrap(),SETTINGS);
  assert_eq!(prepare_ping_files(&dir).unwrap(),p);
  let _=fs::remove_dir_all(&dir);
 }
 #[test] fn snapshot_roundtrip(){let p=q(0.1,0.9,Some(100));assert_eq!(decode(&encode(p)),Some(p));assert!(decode("garbage").is_none());}
}

#[test]
#[ignore="Signed-in CLI, one isolated minimal ping per AGY pool"]
fn live_agy_ping(){
 let root=std::env::temp_dir().join(format!("hcue-check-{}",crate::unique_id()));
 fs::create_dir(&root).unwrap();
 for i in 0..2{
 let r=ping(&executable().unwrap(),&root,i,&AtomicBool::new(false)).unwrap();
 println!("{} real ping OK; input={} cached={} output={} thinking={}",NAMES[i],r.input_tokens,r.cache_read_tokens,r.output_tokens,r.thinking_tokens);
 }
 fs::remove_dir_all(root).unwrap();
}
