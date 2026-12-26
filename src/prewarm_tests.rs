use super::*;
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
#[test] fn limited_query_retry(){assert_eq!((retry_delay(1),retry_delay(2),retry_delay(3),retry_delay(4)),(Some(60),Some(300),Some(900),None));}
#[test] fn official_json_completion_must_be_real(){assert!(turn_completed(br#"{"type":"thread.started","thread_id":"test-id"}
{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":1}}"#));assert!(!turn_completed(br#"{"type":"thread.started"}
{"type":"turn.failed"}"#));}

#[test]fn ping_receipt_contains_session_id_and_tokens(){
 let good=br#"{"type":"thread.started","thread_id":"test-id"}
{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":2}}"#;
 let r=completion(good).unwrap();assert_eq!(r.id,"test-id");assert_eq!(r.output_tokens,2);
 assert!(completion(br#"{"type":"thread.started"}
{"type":"turn.completed","usage":{"output_tokens":2}}"#).is_none());
}