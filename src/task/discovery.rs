use super::*;

impl Scheduler {
 pub fn auto(&mut self,on:bool,now:u64)->R<()>{
 if let Some(e)=&self.error{return Err(e.clone())}
 self.since=if on{now}else{0};
 self.next_scan=0;
 self.discovery_error=None;
 if !on{
 if let Some((_,stop))=self.scan.take(){stop.store(true,Ordering::Release)}
 let tasks=&mut self.pools[0];
 if let Some(w)=&self.workers[0]{
 if tasks.iter().any(|t|t.id==w.id&&t.automatic&&t.status!=Running){w.stop()}
 }
 tasks.retain(|t| !t.automatic||t.status!=Armed);
 for t in tasks.iter_mut().filter(|t|t.automatic&&t.status==Paused){t.resume_opt_in=false;t.automatic=false;}
 }
 self.save()
 }
 pub fn recheck(&mut self){self.next_scan=0}
 pub fn bind(&mut self,pool:usize,s:&Session,dir:&Path,at:u64,old:Option<&str>,model:&str,effort:&str)->R<()>{
 if self.error.is_some(){return Err("预约不可写".into())}
 if !s.bindable()||!sessions::valid(&s.id)||s.turn.is_empty(){return Err("对话状态待确认".into())}
 if pool==0&&!sessions::same(&s.cwd,dir){return Err("对话目录不一致".into())}
 if self.pools.iter().flatten().any(|t|t.session==s.id&&t.pending()&&Some(t.id.as_str())!=old){return Err("对话已预约".into())}
 if let Some(id)=old{
 let t=self.pools[pool].iter_mut().find(|t|t.id==id&&t.status==Paused).ok_or("任务已变化")?;
 if !sessions::same(dir,t.worktree_path.as_ref().unwrap_or(&t.repo_root)){return Err("必须选择原工作目录".into())}
 t.session=s.id.clone();t.turn=s.turn.clone();t.title=s.title.clone();
 if !model.trim().is_empty(){t.model=model.trim().to_string();t.effort=effort.trim().to_string();}
 t.summary="已绑定，请开启续跑".into();t.resume_opt_in=false;t.automatic=false;
 return self.save()
 }
 self.enqueue(pool,dir,Some(s),at,false,model,effort)
 }
 pub fn retry(&mut self,pool:usize,id:&str)->R<()>{
 if self.error.is_some(){return Err("预约不可写".into())}
 let list=&mut self.pools[pool];
 let t=list.iter().find(|t|t.id==id).ok_or("任务已清除")?;
 if !t.can_retry(){return Err("无法确认安全重试".into())}
 if list.iter().any(|x|x.pending()&&((!t.session.is_empty()&&x.session==t.session)||t.spec_path.is_some()&&x.spec_path==t.spec_path)){return Err("任务已在队列".into())}
 let t=list.iter_mut().find(|t|t.id==id).unwrap();
 t.status=if t.worktree_path.is_some(){Paused}else{Armed};
 t.resume_opt_in=t.status==Paused;
 t.automatic=false;t.retries=0;t.conflicts=0;t.retry_at=0;t.fire_at=prewarm::now();t.summary.clear();self.save()
 }
 pub fn discard(&mut self,pool:usize,id:&str)->R<()>{
 let i=self.pools[pool].iter().position(|t|t.id==id&&t.status==Paused).ok_or("任务已变化")?;
 runner::discard(&self.pools[pool][i])?;
 self.action(pool,i,false,None)
 }
 pub(super) fn discover(&mut self,items:Vec<Session>,now:u64)->bool{
 if self.since==0{return false}
 let mut changed=false;
 for s in items.into_iter().filter(|s|s.state==sessions::LIMITED){
 let key=format!("{}:{}",s.id,s.turn);
 if s.at<=self.since||s.at>now||self.consumed.contains(&key)||!sessions::valid(&s.id)||!sessions::valid(&s.turn){continue}
 let skip=self.pools.iter().flatten().any(|t|t.session==s.id&&(t.pending()||t.turn==s.turn))
 || s.cwd.starts_with(std::env::temp_dir().join("hcue-wt"))||s.cwd.starts_with(self.root.join("prewarm-work"))
 ||s.cwd.components().any(|x|x.as_os_str().to_string_lossy().starts_with("hcue-check-"));
 self.consumed.push(key);
 if self.consumed.len()>2048{self.consumed.remove(0);}
 if skip {let _=self.save();continue}
 // Store the decision in the same atomic write as the new queue entry.
 let pref_model = self.prefs[0].model.clone();
 let pref_effort = self.prefs[0].effort.clone();
 if self.enqueue(0,&s.cwd,Some(&s),0,true,&pref_model,&pref_effort).is_err(){self.discovery_error=Some("中断项目无法预约".into());let _=self.save();}
 changed=true;
 }
 changed
 }
 pub(super) fn poll_discovery(&mut self,now:u64)->bool{
 if self.since==0||self.error.is_some(){return false}
 if self.scan.as_ref().is_some_and(|(h,_)|h.is_finished()){
 let (h,_)=self.scan.take().unwrap();
 self.next_scan=now+60;
 match h.join(){
 Ok(Ok(items))=>{let previous=self.discovery_error.take();return self.discover(items,now)||previous.is_some()}
 _=>{self.discovery_error=Some("会话读取失败，稍后重试".into());return true}
 }
 }
 if self.scan.is_none()&&now>=self.next_scan{
 let stop=Arc::new(AtomicBool::new(false));let cancel=stop.clone();let root=self.root.clone();
 self.scan=Some((thread::spawn(move||sessions::list(&root,0,None,None,&cancel)),stop));
 }
 false
 }
}
impl Task{
 pub fn can_retry(&self)->bool{
 self.status==Failed&&matches!(self.summary.as_str(),trace::BUSY|"额度未回满"|"额度查询失败"|"原对话未找到"|"无法启动 CLI"|"对话状态待确认") &&
 (!self.session.is_empty()||self.spec_path.is_some()&&self.worktree_path.is_none())
 }
 pub fn label(&self)->&str{
 match self.status{
 Done if self.spec_path.is_some()=>"已完成",
 Done=>"本轮完成",
 Armed if self.summary.is_empty()=>if self.automatic{"等额度恢复"}else{"回满+2m"},
 Running if self.summary.is_empty()=>"正在接入",
 Paused if self.resume_opt_in && self.summary!="占用，稍后复核"=>"等额度恢复",
 _=>&self.summary
 }
 }
}
