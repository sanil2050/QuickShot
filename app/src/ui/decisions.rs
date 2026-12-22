//! An advisory choice can only reach the activity log and toast.
use super::*;
use serde_json::{json, Value};
use windows::core::{w, PCWSTR};
use windows::Win32::Networking::WinHttp::*;
use std::{ffi::c_void, ptr::{null, null_mut}};

struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) { unsafe { let _ = WinHttpCloseHandle(self.0); } }
}

fn post(key: &str, body: &[u8]) -> Result<Value, String> {
    if key.is_empty() || !key.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c)) {
        return Err("Check Gemini API key".into());
    }
    let error = |_| "Decision network error".to_string();
    let headers: Vec<u16> = format!("Content-Type: application/json\r\nx-goog-api-key: {key}\r\n").encode_utf16().collect();
    unsafe {
        let session = Handle(WinHttpOpen(w!("QuickShot"), WINHTTP_ACCESS_TYPE_NO_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() { return Err("Cannot start HTTP".into()); }
        WinHttpSetTimeouts(session.0, 2500, 3000, 3000, 5000).map_err(error)?;
        let conn = Handle(WinHttpConnect(session.0, w!("generativelanguage.googleapis.com"), 443, 0));
        if conn.0.is_null() { return Err("Cannot connect".into()); }
        let req = Handle(WinHttpOpenRequest(conn.0, w!("POST"), w!("/v1beta/decisions"), PCWSTR::null(), PCWSTR::null(), null(), WINHTTP_FLAG_SECURE));
        if req.0.is_null() { return Err("Cannot open request".into()); }
        WinHttpSetOption(Some(req.0), WINHTTP_OPTION_REDIRECT_POLICY, Some(&WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes())).map_err(error)?;
        let n = body.len() as u32;
        WinHttpSendRequest(req.0, Some(&headers), Some(body.as_ptr().cast()), n, n, 0).map_err(error)?;
        WinHttpReceiveResponse(req.0, null_mut()).map_err(error)?;
        let mut status = 0u32;
        let mut size = 4;
        WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(),
            Some((&mut status as *mut u32).cast()), &mut size, null_mut()).map_err(error)?;
        if status != 200 { return Err(format!("Decision HTTP {status}")); }
        let mut data = Vec::new();
        let mut buf = [0u8;4096];
        loop {
            let mut got = 0;
            WinHttpReadData(req.0, buf.as_mut_ptr().cast(), 4096, &mut got).map_err(error)?;
            if got == 0 { break; }
            data.extend_from_slice(&buf[..got as usize]);
            if data.len() > 65536 { return Err("Response too large".into()); }
        }
        serde_json::from_slice(&data).map_err(|_| "Invalid response".into())
    }
}

fn select(v: &Value, labels: &[&str]) -> Option<usize> {
    let a = &v["answers"]["answer"];
    if !(0.90..=1.0).contains(&a["confidence"].as_f64()?) { return None; }
    let choice = a["choice"].as_str()?;
    (0..labels.len()).find(|i| choice == ((b'A'+*i as u8) as char).to_string())
}

fn advise(key: &str, prompt: &str) -> Result<String,String> {
    let mut parts = prompt.split('|').map(str::trim);
    let intent = parts.next().unwrap_or_default();
    let labels: Vec<_> = parts.collect();
    if intent.is_empty() || intent.len()>500 || !(2..=8).contains(&labels.len()) ||
        labels.iter().enumerate().any(|(i,l)| l.is_empty() || l.len()>100 || labels[..i].iter().any(|x|x.eq_ignore_ascii_case(l))) {
        return Err("Use decide <request> | <choice A> | <choice B>".into());
    }
    let mut criteria = json!({"N":"No unique match or insufficient information"});
    for (i,label) in labels.iter().enumerate() { criteria[((b'A'+i as u8) as char).to_string()] = json!(label); }
    let body = json!({"model":"gemini-decision-2","input":intent,"questions":{"answer":{
        "type":"choice","instructions":"Pick the single best matching option. Choose N if uncertain or ambiguous.",
        "criteria":criteria}}});
    let v = post(key,body.to_string().as_bytes())?;
    Ok(select(&v,&labels).map(|i|format!("Suggestion: {}",labels[i])).unwrap_or_else(||"No confident match".into()))
}

impl QuickShotApp {
    pub(super) fn start_decision(&mut self, text: &str) {
        if self.decision.is_some() { self.show_toast("Decision already pending"); return; }
        let key = self.config.gemini_api_key.trim().to_owned();
        let prompt = text.to_owned();
        let (tx,rx) = mpsc::channel();
        self.overlay.hint_pointer("thinking", 1200);
        self.decision = Some(rx);
        thread::spawn(move || {
            let start = Instant::now();
            let result = advise(&key,&prompt).unwrap_or_else(|e|e);
            let _ = tx.send(format!("{result} ({} ms) · no action",start.elapsed().as_millis()));
        });
    }

    pub(super) fn poll_decision(&mut self) {
        if let Some(rx) = &self.decision {
            let msg = match rx.try_recv() {
                Ok(m) => m,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(_) => "Decision cancelled".into(),
            };
            self.decision = None;
            self.log("Decision 2", &msg, ActivityKind::Info);
            self.show_toast(msg);
        }
    }
}

#[test]
fn uncertain_or_invented_choice_abstains() {
    for (k,c) in [("A",0.2),("N",1.0),("C",1.0),("click",1.0)] {
        assert_eq!(select(&json!({"answers":{"answer":{"choice":k,"confidence":c}}}), &["yes","no"]),None);
    }
}
#[test]
#[ignore = "uses configured Gemini quota"]
fn decision_smoke() {
    let start = Instant::now();
    let response = advise(AppConfig::load().gemini_api_key.trim(),"Start File Explorer | Explorer | Notepad").unwrap();
    println!("{response} {} ms",start.elapsed().as_millis());
    assert_eq!(response,"Suggestion: Explorer");
}
