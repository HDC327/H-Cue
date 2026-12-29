//! Drill-down views use the existing flyout. Rows capture stable IDs, never queue indexes.
use super::*;
use task::{sessions::Session,trace};
use serde_json::json;
use native::local_time;

#[derive(Clone,Default)]
pub enum Act{
 #[default] None,
 Close,Page(i32),Enable(bool),Scan(Option<String>),Filter,Select(Session,Option<String>),
 Detail(String),Retry(String),Copy(String),Log(String),ConfirmDrop(String),Drop(String)
}
pub struct Sheet{
 pool:usize,title:String,hint:String,rows:Vec<(String,String,Act)>,page:usize,
 buttons:Vec<(String,Act)>,
 scan:Option<(thread::JoinHandle<R<Vec<Session>>>,Arc<AtomicBool>,Option<String>)>,
}
impl Drop for Sheet{
 fn drop(&mut self){if let Some((_,cancel,_))=&self.scan{cancel.store(true,Ordering::Release)}}
}
impl Sheet{
 fn new(pool:usize,title:&str,hint:&str)->Self{
 Self{pool,title:title.into(),hint:hint.into(),page:0,rows:vec![],buttons:vec![],scan:None}
 }
 fn button(&mut self,name:&str,a:Act){self.buttons.push((name.into(),a))}
 fn row(&mut self,text:&str,sub:&str,a:Act){self.rows.push((text.into(),sub.into(),a))}
 pub fn binding(&self)->Option<String>{self.rows.iter().find_map(|(_,_,a)|match a{Act::Select(_,Some(id))=>Some(id.clone()),_=>None})}
 pub fn hit(&self,x:i32,y:i32)->Hit{
 let y=y-render::HEADER;
 if (346..416).contains(&x)&&(8..40).contains(&y){return Hit::Sheet(9)}
 if (18..418).contains(&x)&&(64..274).contains(&y){return Hit::Sheet(((y-64)/42) as usize)}
 if (18..418).contains(&x)&&(282..318).contains(&y){return Hit::Sheet(5+((x-18)/134) as usize)}
 Hit::None
 }
 fn buttons(&self)->Vec<(String,Act)>{
 let mut b=self.buttons.clone();
 if self.rows.len()>5{
 b.truncate(1);
 b.push(("上一页".into(),Act::Page(-1)));b.push(("下一页".into(),Act::Page(1)));
 }
 b
 }
 fn action(&self,n:usize)->Act{
 match n{
 9=>Act::Close,
 0..=4=>self.rows.get(n+self.page*5).map(|v|v.2.clone()).unwrap_or_default(),
 _=>self.buttons().get(n-5).map(|v|v.1.clone()).unwrap_or_default()
 }
 }
 pub unsafe fn draw(&self,b:&mut render::Surface,h:Hit){
 let text=0xf5f6f9;let muted=0xabb3c2;let cyan=0x75d4eb;
 let title=if self.rows.len()>5{format!("{}   {}/{}",self.title,self.page+1,self.rows.len().div_ceil(5))}else{self.title.clone()};
 b.text(&title,22,8,315,30,16,true,text,false);
 b.text("返回",346,8,70,30,13,false,if h==Hit::Sheet(9){text}else{cyan},true);
 b.text(&self.hint,22,37,392,22,12,false,muted,false);
 for (j,(line,sub,a)) in self.rows.iter().skip(self.page*5).take(5).enumerate(){
 let y=64+j as i32*42;
 let active=!matches!(a,Act::None);
 if active{b.round(18,y,400,39,6.,if h==Hit::Sheet(j){0x39414d}else{0x2d323c})}
 b.text(line,26,y+1,366,if sub.is_empty(){36}else{20},13,false,text,false);
 if !sub.is_empty(){b.text(sub,26,y+20,366,17,11,false,muted,false)}
 if active{b.text("›",392,y,20,37,17,false,cyan,true)}
 }
 for (j,(label,_)) in self.buttons().iter().enumerate(){
 let x=18+j as i32*134;
 b.round(x,282,127,34,7.,if h==Hit::Sheet(5+j){0x43515d}else if j==0{0x344b57}else{0x30343e});
 b.text(label,x,282,127,34,13,false,if j==0{cyan}else{text},true)
 }
 }
}
impl App{
 pub fn auto_sheet(&mut self,p:usize){
 let on=self.scheduler.since!=0;
 let mut s=Sheet::new(p,"自动续跑","只跟踪开启以后发生的额度中断");
 if p!=0{
 s.hint="此客户端暂不支持可靠识别外部额度中断".into();
 s.row("可按会话编号手动预约","Gemini 和 Claude 共享 agy 会话列表。",Act::Scan(None));
 }else{
 s.row("仅处理当前账号中明确因额度耗尽而失败的对话","额度恢复后在原目录继续，可能修改项目文件。",Act::None);
 s.row("不会接管主动停止、等待确认或状态不明的对话","对话被占用时有限复核，不强行抢占。",Act::None);
 s.row("关闭后撤销未发出的自动预约","手动预约和正在执行的任务会保留。",Act::None);
 s.button(if on{"关闭自动续跑"}else{"开启自动续跑"},Act::Enable(!on));
 }
 self.sheet=Some(s)
 }
 pub fn scan_sheet(&mut self,p:usize,old:Option<String>,dir:Option<std::path::PathBuf>){
 let mut s=Sheet::new(p,"续跑对话","正在读取会话状态…");
 let root=self.root.clone();let stop=Arc::new(AtomicBool::new(false));let flag=stop.clone();
 s.scan=Some((thread::spawn(move||task::sessions::list(&root,p,None,dir.as_deref(),&flag)),stop,old));
 self.sheet=Some(s)
 }
 pub fn poll_sheet(&mut self)->bool{
 let Some(s)=self.sheet.as_mut() else{return false};
 if !s.scan.as_ref().is_some_and(|x|x.0.is_finished()){return false}
 let (worker,_,old)=s.scan.take().unwrap();
 match worker.join(){
 Ok(Ok(list))=>{
 s.hint=if list.is_empty(){"未找到对应会话"}else if s.pool==0{"中断优先 · 选择后预约在原项目续跑"}else{"agy 共享列表 · 请选择正确的会话和原工作目录"}.into();
 for x in list{
 let label=if s.pool==0{x.cwd.file_name().unwrap_or_default().to_string_lossy().to_string()}else{"agy".into()};
 let time=if s.pool==0{local_time(x.at)}else{x.modified.clone()};
 s.row(&format!("{}   ·   {}",label,x.state),&format!("{time}     #{}",x.short()),if x.bindable(){Act::Select(x,old.clone())}else{Act::None});
 }
 }
 _=>s.hint="读取失败，请确认客户端可用并已登录".into()
 }
 if s.pool==0{s.button("按目录筛选",Act::Filter)}else{s.button("刷新",Act::Scan(old))}
 true
 }
 pub fn history_sheet(&mut self,p:usize){
 let mut s=Sheet::new(p,"最近记录","仅保留最近 10 个任务的执行记录");
 for h in trace::history(&self.root).into_iter().filter(|h|h["pool"]==p){
 let id=h["task"].as_str().unwrap_or("");
 s.row(&format!("{}   ·   {}",h["kind"].as_str().unwrap_or(""),h["summary"].as_str().unwrap_or("")),&format!("{}     #{}",local_time(h["updated"].as_u64().unwrap_or(0)),&id[id.len().saturating_sub(8)..]),Act::Detail(id.into()))
 }
 if s.rows.is_empty(){s.hint="暂无执行记录".into()}
 self.sheet=Some(s)
 }
 pub fn detail_sheet(&mut self,p:usize,id:&str){
 let task=self.scheduler.pools[p].iter().find(|t|t.id==id);
 let hist=trace::read(&self.root,id).unwrap_or_default();
 let a=trace::recent(&hist);
 let status=task.map(|t|t.label()).or_else(||hist["summary"].as_str()).unwrap_or("无执行记录");
 let mut s=Sheet::new(p,status,&format!("任务  {id}"));
 let advice=trace::advice(if status=="顺延待发"{"等额度恢复"}else{status});
 let [first, second] = render::preview_lines(advice, |line| line.chars().count() <= 27);
 s.row(&first, &second, Act::None);
 let session=task.map(|t|t.session.as_str()).or_else(||a["session"].as_str()).filter(|s|task::sessions::valid(s)).unwrap_or("");
 let target=if session.is_empty(){"尚无会话回执".into()}else{format!("会话  #{}",&session[session.len().saturating_sub(8)..])};
 let due=task.map(|t|t.fire_at).or_else(||a["scheduled"].as_u64()).unwrap_or(0);
 s.row(&format!("{target}    ·    预约 {}",local_time(due)),&task.map(|t|t.name()).unwrap_or_default(),Act::None);
 let events=a["events"].as_array().into_iter().flatten().map(|v|format!("{}   {}",local_time(v[0].as_u64().unwrap_or(0)).split_whitespace().last().unwrap_or(""),v[1].as_str().unwrap_or(""))).collect::<Vec<_>>();
 for pair in events[events.len().saturating_sub(6)..].chunks(2){s.row(&pair.join("     →     "),"",Act::None)}
 if let Some(t)=task{
 if t.status==task::Status::Paused && t.summary==trace::NEED_BIND{s.button("绑定原对话",Act::Scan(Some(id.into())))}
 else if t.can_retry(){s.button("复核并重试",Act::Retry(id.into()))}
 else if t.status==task::Status::Paused && t.worktree_path.is_some(){s.button("丢弃副桌",Act::ConfirmDrop(id.into()))}
 }
 let info=task::diagnostics::query(&self.root,"diagnose_failure",&json!({"id":id})).unwrap_or_else(|_|json!({"task":id,"status":status,"due":due,"session":session,"advice":advice}));
 s.button("复制排查信息",Act::Copy(format!("请排查这条 H-Cue 任务，先核实是否已发送，勿重复执行。\n{info}")));
 if self.root.join("task-logs").join(format!("{id}.log")).is_file(){s.button("查看本机日志",Act::Log(id.into()))}
 self.sheet=Some(s)
 }
 pub unsafe fn sheet_click(&mut self,n:usize)->R<()>{
 let Some(s)=self.sheet.as_mut() else{return Ok(())};
 let p=s.pool;
 match s.action(n){
 Act::Close=>self.sheet=None,
 Act::Page(delta)=>s.page=s.page.saturating_add_signed(delta as isize).min(s.rows.len().saturating_sub(1)/5),
 Act::Enable(on)=>{self.scheduler.auto(on,prewarm::now())?;self.sheet=None;}
 Act::Scan(old)=>self.scan_sheet(p,old,None),
 Act::Select(x,old) if p==0=>{
 let at=if old.is_some(){0}else{task::trigger(self.quota.providers[p].quota,prewarm::now())?};
 self.scheduler.bind(p,&x,&x.cwd,at,old.as_deref())?;
 self.sheet=None;self.set_status("已绑定原对话",true,true)
 }
 Act::Select(x,old)=>{self.pending_selection=Some((x,old));self.modal=true;PostMessageW(self.cap,PICK,p,0);}
 Act::Filter=>{self.modal=true;PostMessageW(self.cap,PICK,p,0);}
 Act::Detail(id)=>self.detail_sheet(p,&id),
 Act::Copy(info)=>{native::clipboard(self.panel,&info)?;self.set_status("排查信息已复制",true,true)}
 Act::Log(id)=>{
 if !trace::safe_id(&id){return Err("日志编号错误".into())}
 let log=self.root.join("task-logs").join(format!("{id}.log"));
 if !log.is_file(){return Err("日志已清理".into())}
 std::process::Command::new("notepad.exe").arg(log).spawn().map_err(|_|"无法打开本机日志")?;
 }
 Act::Retry(id)=>{self.scheduler.retry(p,&id)?;self.sheet=None}
 Act::ConfirmDrop(id)=>{
 let mut confirm=Sheet::new(p,"丢弃临时副桌？","未提交的文件和改动将永久丢失。仅清除任务行可保留现场。");
 confirm.button("保留现场",Act::Close);confirm.button("确认丢弃",Act::Drop(id));self.sheet=Some(confirm)
 }
 Act::Drop(id)=>{self.scheduler.discard(p,&id)?;self.sheet=None}
 Act::None=>{}
 }
 Ok(())
 }
}

#[cfg(test)]
mod tests {
 use super::*;

 #[test]
 fn advice_lines_respect_chinese_punctuation_wrapping() {
  for reason in [
   trace::BUSY,
   "占用，稍后复核",
   "运行服务不可用，未提交",
   "登录已过期",
   "原对话已有变化",
   trace::NEED_BIND,
   "本轮完成",
   "副桌未清理，请检查未提交改动",
   "未知原因",
  ] {
   let advice = trace::advice(reason);
   let [l1, l2] = render::preview_lines(advice, |line| line.chars().count() <= 27);
   assert!(!l1.is_empty());
   assert!(!l2.starts_with(['。', '，', '、', '；', '：', '！', '？']), "reason={reason} l1={l1} l2={l2}");
   assert!(!l2.ends_with('…'), "advice should fit in two lines without truncation: {advice}");
  }
 }
}
