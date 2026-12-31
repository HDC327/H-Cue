//! Read-only projection. Never call Scheduler::load here: startup performs recovery.
use super::*;
use std::io::{BufRead,Write,Read};

pub fn snapshot(root:&Path)->R<Value>{
 let p=root.join("tasks-state.json");
 if !p.exists(){return Ok(json!({"codex":[],"gemini":[],"claude":[]}))}
 let v:Value=serde_json::from_slice(&fs::read(p).map_err(|_|"队列读取失败")?).map_err(|_|"队列损坏")?;
 for pool in ProviderId::ALL{
 if !v[pool.key()].as_array().is_some_and(|a|a.iter().all(|x|Task::parse(x).is_some())){return Err("队列损坏".into())}
 }
 Ok(v)
}
fn report(root:&Path,v:&Value)->Value{
 let id=v["task"].as_str().unwrap_or("");
 let label=v["summary"].as_str().unwrap_or(trace::UNCERTAIN);
 let mut v=v.clone();
 v["advice"]=json!(trace::advice(label));
 v["log_available"]=json!(trace::safe_id(id)&&root.join("task-logs").join(format!("{id}.log")).is_file());
 v
}
pub fn query(root:&Path,name:&str,args:&Value)->R<Value>{
 let limit=args["limit"].as_u64().unwrap_or(10).clamp(1,40) as usize;
 let pool=args["pool"].as_u64().unwrap_or(0);
 if pool>2{return Err("额度池无效".into())}
 let now=prewarm::now();
 let result=match name{
 "list_sessions"=>Value::Array(sessions::list(root,pool as usize,None,None,&AtomicBool::new(false))?.iter().take(limit).map(Session::public).collect()),
 "health_check"=>json!({"queue_readable":snapshot(root).is_ok(),"history_count":trace::history(root).len(),"codex":prewarm::executable().is_ok(),"agy":agy::executable().is_ok()}),
 "list_prompts"=>{
 let stage_filter=match args.get("stage"){
 None|Some(Value::Null)=>None,
 Some(v)=>match v.as_u64(){Some(s) if s<=2=>Some(s as usize),_=>return Err("阶段无效".into())},
 };
 let include_body=match args.get("include_body"){
 None|Some(Value::Null)=>true,
 Some(v)=>v.as_bool().ok_or("参数 include_body 无效")?,
 };
 let items=crate::load(root).map_err(|_|"读取 PROMPTS.md 失败")?;
 let (usage_available,usage_opt,usage_error)=match crate::usage::load_strict(root){
 Ok(u)=>(true,u,None),
 Err(e)=>(false,None,Some(e)),
 };
 let prompts:Vec<Value>=items.iter().filter(|p|stage_filter.is_none_or(|s|p.stage==s)).map(|p|{
 let entry=usage_opt.as_ref().and_then(|u|u.find_ci(&p.id));
 let mut obj=json!({
 "id":p.id,
 "stage":p.stage,
 "stage_name":crate::STAGES.get(p.stage).copied().unwrap_or(""),
 "title":p.title,
 "usage":crate::usage::summary_json(entry,now),
 });
 if include_body{obj["body"]=json!(p.body);}
 obj
 }).collect();
 let mut retired=Vec::new();
 if stage_filter.is_none(){
 if let Some(u)=&usage_opt{
 for (id,e) in &u.items{
 if !items.iter().any(|p|p.id.eq_ignore_ascii_case(id)){
 let mut s=crate::usage::summary_json(Some(e),now);
 s["id"]=json!(id);
 retired.push(s);
 }
 }
 }
 }
 let tracking_since=usage_opt.as_ref().map(|u|u.tracking_since).filter(|&t|t>0);
 json!({
 "prompt_file":"PROMPTS.md",
 "usage_available":usage_available,
 "usage_error":usage_error,
 "tracking_since":tracking_since,
 "prompts":prompts,
 "retired_usage":retired,
 })
 }
 "list_tasks"=>{
 let snap=snapshot(root)?;
 let mut tasks=vec![];
 for p in ProviderId::ALL{
 if args["pool"].is_u64()&&p.index()!=pool as usize{continue}
 for t in snap[p.key()].as_array().unwrap().iter().filter_map(Task::parse){
 let mut label=t.label().to_owned();
 if t.status==Running{
 label=trace::read(root,&t.id).filter(|h|trace::recent(h)["events"][0][0].as_u64().is_some_and(|a|a>=t.attempt_at)).and_then(|v|v["summary"].as_str().map(str::to_owned)).unwrap_or(trace::UNCERTAIN.into());
 }
 tasks.push(json!({"task":t.id,"pool":p.index(),"session":t.session,"status":label,"due":t.fire_at,"attempt":t.attempt_at,"model":t.model,"effort":t.effort}));
 }
 }
 let recent:Vec<_>=trace::history(root).iter().filter(|v|!args["pool"].is_u64()||v["pool"]==pool).take(limit).map(|v|json!({"task":v["task"],"pool":v["pool"],"updated":v["updated"],"summary":v["summary"],"attempt":trace::recent(v)["id"]})).collect();
 json!({"queue":tasks,"recent":recent,"auto_since":snap["auto_since"]})
 }
 "get_attempt"|"diagnose_failure"=>{
 let id=args["id"].as_str().filter(|x|trace::safe_id(x)).ok_or("需要任务或尝试编号")?;
 let mut v=trace::read(root,id).or_else(||trace::history(root).into_iter().find(|v|v["attempts"].as_array().is_some_and(|a|a.iter().any(|x|x["id"]==id)))).ok_or("没有该记录")?;
 if v["task"]!=id{
 let a=v["attempts"].as_array().unwrap().iter().find(|a|a["id"]==id).unwrap().clone();
 v["summary"]=a["events"].as_array().and_then(|a|a.last()).map(|x|x[1].clone()).unwrap_or_default();
 v["attempts"]=json!([a]);
 }
 report(root,&v)
 }
 _=>return Err("未知查询".into())
 };
 Ok(json!({"as_of":now,"result":result}))
}
fn tools()->Value{
 Value::Array([("health_check","检查本地队列与客户端"),("list_sessions","当前账号近期会话状态，不含正文"),("list_tasks","队列和最近记录，含任务与尝试编号"),("get_attempt","按编号读取执行时间线"),("diagnose_failure","按编号查看错误阶段及建议"),("list_prompts","当前词库正文与近期使用频次统计（只读，不含剪贴板内容）")].iter().map(|(name,desc)|{
 let schema=match *name{
 "health_check"=>json!({"type":"object","additionalProperties":false}),
 "list_tasks"|"list_sessions"=>json!({"type":"object","properties":{"pool":{"type":"integer","description":"0 Codex, 1 Gemini, 2 Claude。agy 两池共享列表","minimum":0,"maximum":2},"limit":{"type":"integer","minimum":1,"maximum":40}},"additionalProperties":false}),
 "list_prompts"=>json!({"type":"object","properties":{"stage":{"type":"integer","description":"可选按阶段筛选：0 需求, 1 优化, 2 验收","minimum":0,"maximum":2},"include_body":{"type":"boolean","description":"是否包含提示词正文，默认 true"}},"additionalProperties":false}),
 _=>json!({"type":"object","properties":{"id":{"type":"string","pattern":"^[0-9-]+$"}},"required":["id"],"additionalProperties":false})
 };
 json!({"name":name,"description":desc,"inputSchema":schema,"annotations":{"readOnlyHint":true,"destructiveHint":false}})
 }).collect())
}
fn rpc(root:&Path,request:Value)->Option<Value>{
 let id=request.get("id")?;
 let p=&request["params"];
 let result=match request["method"].as_str()?{
 "initialize"=>json!({"protocolVersion":match p["protocolVersion"].as_str(){Some(v @ ("2025-11-25"|"2025-06-18"|"2025-03-26"|"2024-11-05"))=>v,_=>"2025-06-18"},"serverInfo":{"name":"h-cue","version":env!("CARGO_PKG_VERSION")},"capabilities":{"tools":{}}}),
 "ping"=>json!({}),
 "tools/list"=>json!({"tools":tools()}),
 "tools/call"=>{
 let r=query(root,p["name"].as_str().unwrap_or(""),&p["arguments"]);
 let bad=r.is_err();
 json!({"content":[{"type":"text","text":r.map(|v|v.to_string()).unwrap_or_else(|e|e)}],"isError":bad})
 }
 _=>return Some(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}}))
 };
 Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
pub fn entry(root:&Path,args:&[String])->Option<i32>{
 match args.get(1)?.as_str(){
 "--mcp"=>{
 let mut stdin=std::io::stdin().lock();let mut out=std::io::stdout().lock();
 loop{
 let mut line=Vec::new();
 if !matches!(stdin.by_ref().take(65537).read_until(b'\n',&mut line),Ok(1..=65536)){break}
 let r=match serde_json::from_slice(&line){
 Ok(v)=>rpc(root,v),Err(_)=>Some(json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}))
 };
 if let Some(v)=r{if writeln!(out,"{v}").and_then(|_|out.flush()).is_err(){break}}
 }
 Some(0)
 }
 "--diagnose"=>{
 let name=args.get(2).map(String::as_str).unwrap_or("health_check");
 let param=args.get(3);
 let params=match name{
 "list_prompts"=>match param{
 Some(s)=>match s.parse::<u64>(){Ok(n)=>json!({"stage":n}),Err(_)=>json!({"stage":s})},
 None=>json!({}),
 },
 n if n.starts_with("list_")=>json!({"pool":param.and_then(|s|s.parse::<u64>().ok())}),
 _=>json!({"id":param}),
 };
 match query(root,name,&params){
 Ok(v)=>{println!("{v}");Some(0)}
 Err(e)=>{println!("{}",json!({"error":e}));Some(1)}
 }
 }
 _=>None
 }
}
