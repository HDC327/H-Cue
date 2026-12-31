//! One file per task. Only the current owner of the attempt writes it.
use super::*;
pub const REPLIED:&str="回复已核对";
pub const BUSY:&str="对话占用，未接上";
pub const UNCERTAIN:&str="结果待确认";
pub const STARTED:&str="已接上，执行中";
pub const NEW_STARTED:&str="副桌执行中";
pub const NEED_BIND:&str="请重新绑定对话";
pub fn advice(reason:&str)->&'static str {
 match reason {
 REPLIED=>"已核对指定回复，副桌已清理，无需提交。",
 owner::MODEL_CONFLICT=>"原客户端只能沿用原模型与强度。请释放占用再重试，或选择原设置重新预约。",
 owner::QUEUED=>"已向原客户端排队，等待此消息的独立回执。",
 owner::OBSERVING|owner::DETACHED=>"由原客户端执行。在此停止跟踪不会中断原客户端，请在原对话查看或停止。",

 BUSY|"占用，稍后复核"=>"原客户端持有写入权。先确认它是否还在工作，释放后再检查。占用不代表正在执行。",
 "运行服务不可用，未提交"|"运行服务异常，请核实"=>"Codex 运行服务报错，请核实工作目录，保留现场后从独立窗口启动工具箱。",
 "已接上，执行中"|"副桌执行中"=>"已收到目标会话的新一轮工作事件，尚未完成。",
 "正在接入"=>"正在复核并连接目标，尚未确认开始工作。",
 "登录已过期"=>"请在原客户端重新登录。",
 "额度未回满"|"未确认回满"|"额度查询失败"=>"刷新额度，检查周余额与下次重置时间。",
 "原对话已有变化"|"对话状态待确认"|"会话目录已变化"=> "先检查原对话，已停止派发，避免重复执行。",
 NEED_BIND=>"旧记录缺少会话编号，请重新选择原对话。",
 "已限流暂停"=>"已保留现场，可等待额度恢复。",
 "本轮完成"=>"收到本轮完成回执。工作成果仍以项目验收为准。",
 "已完成"=>"已验证副桌成果提交。",
 "副桌未清理，请检查未提交改动"=>"已产生提交，检查副桌剩余文件，不要重复执行。",
 "未到执行时间"|"等额度恢复"=>"到期后复核余额和对话状态。",
 _=>"请核实原对话与现场，未确认结果前不要重复发送。"
 }
}
pub fn safe_id(s:&str)->bool{!s.is_empty()&&s.len()<64&&s.bytes().all(|b|b.is_ascii_digit()||b==b'-')}
fn dir(root:&Path)->PathBuf{root.join("task-history")}
fn path(root:&Path,id:&str)->PathBuf{dir(root).join(format!("{id}.json"))}
pub fn read(root:&Path,id:&str)->Option<Value>{
 if !safe_id(id){return None}
 let p=path(root,id);
 if fs::metadata(&p).ok()?.len()>1024*1024{return None}
 serde_json::from_slice(&fs::read(p).ok()?).ok()
}
pub fn history(root:&Path)->Vec<Value>{
 let mut entries=vec![];
 if let Ok(files)=fs::read_dir(dir(root)){
 for item in files.flatten(){
 let p=item.path();
 if p.extension().and_then(|x|x.to_str())!=Some("json"){continue}
 if let Some(v)=p.file_stem().and_then(|x|x.to_str()).and_then(|x|read(root,x)){entries.push(v)}
 }}
 entries.sort_by_key(|x|std::cmp::Reverse(x["updated"].as_u64().unwrap_or(0)));
 entries
}
pub(super) fn prune(root:&Path,protected:&[&str]){
 for item in history(root).into_iter().skip(10){
 if let Some(id)=item["task"].as_str().filter(|s|safe_id(s)&& !protected.contains(s)){
 let _=fs::remove_file(path(root,id));
 let _=fs::remove_file(root.join("task-logs").join(format!("{id}.log")));
 }
 }
}
pub struct Trace { root:PathBuf, data:Value, pub session:String, pub started:bool,pub provisioning:bool, pub answer:String, pub used_tool:bool }
impl Trace {
 pub fn begin(root:&Path,pool:usize,t:&Task)->R<Self>{
 fs::create_dir_all(dir(root)).map_err(|_|"无法保存诊断")?;
 let mut data=read(root,&t.id).unwrap_or_else(||json!({"task":t.id,"pool":pool,"kind":if t.spec_path.is_some(){"MD"}else{"续跑"},"attempts":[]}));
 let a=data["attempts"].as_array_mut().ok_or("诊断记录损坏")?;
 if a.len()>=32 {a.remove(0);}
 a.push(json!({"id":unique_id(),"scheduled":t.fire_at,"session":t.session,"turn":t.turn,"auto":t.automatic,"events":[]}));
 let mut tr=Self{root:root.into(),data,session:t.session.clone(),started:false,provisioning:false,answer:String::new(),used_tool:false};
 tr.event("已触发")?;
 Ok(tr)
 }
 pub fn event(&mut self,label:&str)->R<()>{
 let now=prewarm::now();
 self.data["updated"]=json!(now);
 self.data["summary"]=json!(label);
 let a=self.data["attempts"].as_array_mut().unwrap().last_mut().unwrap();
 a["session"]=json!(self.session);
 a["events"].as_array_mut().unwrap().push(json!([now,label]));
 atomic(&path(&self.root,self.data["task"].as_str().unwrap()),&self.data.to_string()).map_err(|_|"无法保存诊断".into())
 }
 pub fn queued(&mut self,client_id:&str,submission_id:&str)->R<()>{
    let a=self.data["attempts"].as_array_mut().unwrap().last_mut().unwrap();
    a["cli_exit"]=a["exit"].take();
    a["client_message"]=json!(client_id);
    a["submission"]=json!(submission_id);
    self.event(owner::QUEUED)
 }
 pub fn code(&mut self,c:i32){
 self.data["attempts"].as_array_mut().unwrap().last_mut().unwrap()["exit"]=json!(c);
 }
}
pub fn recent(v:&Value)->&Value{v["attempts"].as_array().and_then(|a|a.last()).unwrap_or(&Value::Null)}
pub fn attach(t:&mut Task,v:&Value){
 let a=recent(v);
 if let Some(s)=a["session"].as_str().filter(|x|sessions::valid(x)){t.session=s.into()}
 if let Some(turn)=a["observed_turn"].as_str(){t.turn=turn.into()}
}
impl Trace{
 pub fn observed(&mut self,turn:&str){self.data["attempts"].as_array_mut().unwrap().last_mut().unwrap()["observed_turn"]=json!(turn)}
}
