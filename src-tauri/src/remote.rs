//! Remote help, the store PC's side.
//!
//! siri-api is the manager (remote_hub.py there): this PC says hello and checks its inbox every few seconds while a
//! cashier is logged in. When an admin asks to connect:
//!   1. the cashier sees "<admin> wants to see and control this computer: Allow / Deny" (event `remote-request`);
//!      nobody answering in time counts as Deny;
//!   2. on Allow this PC makes a WebRTC connection straight to the admin's browser: the screen as H.264 video, and a
//!      data channel `input` the admin's mouse and keyboard come back on. siri-api only passes the two setup
//!      messages (offer, answer); the picture never goes through it;
//!   3. while connected the screen shows who is connected, chat and Disconnect (event `remote-state`).
//! All of this lives in a small window of its own, bottom-right and on top (remote_window.rs), not in the billing
//! screen.
//! The connection is encrypted end to end (WebRTC's DTLS/SRTP). Only a session siri-api asked for, that the cashier
//! allowed, is ever answered; one session at a time.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::{MediaEngine, MIME_TYPE_H264};
use webrtc::api::APIBuilder;
use webrtc::data_channel::data_channel_message::DataChannelMessage;
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::interceptor::registry::Registry;
use webrtc::media::Sample;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtp_transceiver::rtp_codec::RTCRtpCodecCapability;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::TrackLocal;

use crate::store_log;

const KEYFRAME_EVERY: u32 = 50;                           // a full picture every 5 s (repairs a lost packet)
const BITRATE: u32 = 1_200_000;
const HELLO_EVERY: Duration = Duration::from_secs(300);

/// A request waiting for the cashier's answer.
#[derive(Clone)]
struct Pending {
    session_id: String,
    admin_name: String,
    ice: Vec<RTCIceServer>,
    asked_at: Instant,
    answer_within: Duration,
}

/// The one live (or connecting) session.
struct Active {
    session_id: String,
    admin_name: String,
    pc: Arc<RTCPeerConnection>,
    stop: Arc<AtomicBool>,
}

static APP: OnceLock<AppHandle> = OnceLock::new();
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static ACTIVE: tokio::sync::Mutex<Option<Active>> = tokio::sync::Mutex::const_new(None);

pub fn app() -> Option<&'static AppHandle> {
    APP.get()
}

fn api() -> String {
    crate::siri_api_base().to_string()
}

fn device() -> Option<(String, String)> {
    store_log::device_and_version()
}

fn emit(event: &str, payload: Value) {
    if let Some(app) = APP.get() {
        let _ = app.emit(event, payload);
    }
}

fn state(state: &str, admin: &str, note: &str) {
    emit("remote-state", json!({"state": state, "admin_name": admin, "note": note}));
    crate::remote_window::on_state(state, admin, note);
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().connect_timeout(Duration::from_secs(5)).timeout(Duration::from_secs(15)).build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// The siri-api login to use (the newest signed-in cashier's), only while online.
fn token() -> Option<String> {
    if !crate::offline_answers::is_online() {
        return None;
    }
    crate::direct::any_siri_token()
}

async fn send(session_id: &str, kind: &str, body: Value) {
    let (Some(t), Some((dev, _))) = (token(), device()) else { return };
    let r = client().post(format!("{}/api/store/remote/send", api())).bearer_auth(t)
        .json(&json!({"device_id": dev, "session_id": session_id, "kind": kind, "body": body})).send().await;
    if let Err(e) = r {
        store_log::event("warn", "remote", &format!("could not tell siri-api `{kind}`: {e}"));
    }
}

/// Start the background inbox check (once, at app start).
pub fn start(app: AppHandle) {
    if APP.set(app).is_err() {
        return;
    }
    tauri::async_runtime::spawn(async {
        let mut last_hello: Option<Instant> = None;
        loop {
            let mut wait = Duration::from_millis(3000);
            if let (Some(t), Some((dev, version))) = (token(), device()) {
                if last_hello.map(|h| h.elapsed() > HELLO_EVERY).unwrap_or(true) {
                    let name = std::env::var("COMPUTERNAME").unwrap_or_default();
                    let ok = client().post(format!("{}/api/store/remote/hello", api())).bearer_auth(&t)
                        .json(&json!({"device_id": dev, "name": name, "app_version": version})).send().await
                        .map(|r| r.status().is_success()).unwrap_or(false);
                    if ok {
                        last_hello = Some(Instant::now());
                    }
                }
                let url = format!("{}/api/store/remote/inbox?device_id={}", api(), urlencoding::encode(&dev));
                match client().get(url).bearer_auth(&t).send().await {
                    Ok(r) if r.status().is_success() => {
                        let body: Value = r.json().await.unwrap_or(Value::Null);
                        if let Some(ms) = body.get("poll_ms").and_then(Value::as_u64) {
                            wait = Duration::from_millis(ms.clamp(250, 10_000));
                        }
                        for m in body.get("messages").and_then(Value::as_array).cloned().unwrap_or_default() {
                            on_message(&m).await;
                        }
                    }
                    Ok(r) if r.status().as_u16() == 404 => last_hello = None, // siri-api forgot this PC: say hello again
                    _ => {}
                }
            }
            expire_pending().await;
            if ACTIVE.lock().await.is_some() {
                wait = wait.min(Duration::from_millis(1000));
            }
            tokio::time::sleep(wait).await;
        }
    });
}

fn ice_from(v: &Value) -> Vec<RTCIceServer> {
    let list = v.as_array().cloned().unwrap_or_default();
    let mut out: Vec<RTCIceServer> = list.iter().filter_map(|s| {
        let urls: Vec<String> = match s.get("urls") {
            Some(Value::String(u)) => vec![u.clone()],
            Some(Value::Array(a)) => a.iter().filter_map(|u| u.as_str().map(str::to_string)).collect(),
            _ => vec![],
        };
        (!urls.is_empty()).then(|| RTCIceServer {
            urls,
            username: s.get("username").and_then(Value::as_str).unwrap_or("").to_string(),
            credential: s.get("credential").and_then(Value::as_str).unwrap_or("").to_string(),
        })
    }).collect();
    if out.is_empty() {
        out.push(RTCIceServer { urls: vec!["stun:stun.l.google.com:19302".into()], ..Default::default() });
    }
    out
}

fn take_pending_if(f: impl FnOnce(&Pending) -> bool) -> Option<Pending> {
    let mut guard = PENDING.lock().ok()?;
    if guard.as_ref().map(f).unwrap_or(false) { guard.take() } else { None }
}

async fn on_message(m: &Value) {
    let sid = m.get("session_id").and_then(Value::as_str).unwrap_or("").to_string();
    let body = m.get("body").cloned().unwrap_or(Value::Null);
    match m.get("kind").and_then(Value::as_str).unwrap_or("") {
        "request" => {
            let admin = body.get("admin_name").and_then(Value::as_str).unwrap_or("An admin").to_string();
            let busy = ACTIVE.lock().await.is_some() || PENDING.lock().map(|p| p.is_some()).unwrap_or(true);
            if busy {
                send(&sid, "deny", json!({"reason": "this computer is already in a session"})).await;
                return;
            }
            let secs = body.get("answer_within").and_then(Value::as_u64).unwrap_or(60).clamp(15, 120) - 5;
            let within = Duration::from_secs(secs);
            if let Ok(mut p) = PENDING.lock() {
                *p = Some(Pending { session_id: sid.clone(), admin_name: admin.clone(), ice: ice_from(&body["ice_servers"]),
                                    asked_at: Instant::now(), answer_within: within });
            }
            store_log::event("info", "remote", &format!("{admin} asks to connect (session {sid})"));
            emit("remote-request", json!({"session_id": sid, "admin_name": admin, "seconds": secs}));
            crate::remote_window::on_request(&sid, &admin, secs);
        }
        "answer" => {
            let sdp = body.get("sdp").and_then(Value::as_str).unwrap_or("").to_string();
            let pc = ACTIVE.lock().await.as_ref().filter(|a| a.session_id == sid).map(|a| a.pc.clone());
            if let Some(pc) = pc {
                // only an offer still waiting takes an answer; a repeat of one already applied is skipped
                if pc.signaling_state() != webrtc::peer_connection::signaling_state::RTCSignalingState::HaveLocalOffer {
                    return;
                }
                let candidates = sdp.lines().filter(|l| l.contains("a=candidate")).map(|l| {
                    l.split_whitespace().nth(4).unwrap_or("?").to_string() + " " + l.split_whitespace().nth(7).unwrap_or("?")
                }).collect::<Vec<_>>();
                store_log::event("info", "remote", &format!("answer arrived: {candidates:?}"));
                match RTCSessionDescription::answer(sdp) {
                    Ok(desc) => {
                        if let Err(e) = pc.set_remote_description(desc).await {
                            store_log::event("warn", "remote", &format!("the admin's answer was not accepted: {e}"));
                            stop("the connection could not be set up", true).await;
                        }
                    }
                    Err(e) => store_log::event("warn", "remote", &format!("a bad answer: {e}")),
                }
            }
        }
        "end" => {
            let reason = body.get("reason").and_then(Value::as_str).unwrap_or("ended").to_string();
            if take_pending_if(|p| p.session_id == sid).is_some() {
                state("idle", "", &reason);
            }
            if ACTIVE.lock().await.as_ref().map(|a| a.session_id == sid).unwrap_or(false) {
                stop(&reason, false).await;
            }
        }
        _ => {}
    }
}

/// Nobody pressed Allow in time: Deny.
async fn expire_pending() {
    if let Some(p) = take_pending_if(|p| p.asked_at.elapsed() > p.answer_within) {
        store_log::event("info", "remote", &format!("no answer to {} (session {}): refused", p.admin_name, p.session_id));
        send(&p.session_id, "deny", json!({"reason": "no answer at the store"})).await;
        state("idle", "", "no answer");
    }
}

/// The cashier's answer to the request (the screen calls this).
#[tauri::command]
pub async fn remote_respond(session_id: String, allow: bool) -> Result<(), String> {
    let Some(p) = take_pending_if(|p| p.session_id == session_id) else {
        return Err("This request is no longer waiting".into());
    };
    if !allow {
        store_log::event("info", "remote", &format!("the store refused {} (session {})", p.admin_name, p.session_id));
        send(&p.session_id, "deny", json!({"reason": "the store said no"})).await;
        state("idle", "", "refused");
        return Ok(());
    }
    store_log::event("info", "remote", &format!("the store allowed {} (session {})", p.admin_name, p.session_id));
    send(&p.session_id, "accept", json!({})).await;
    state("connecting", &p.admin_name, "");
    if let Err(e) = connect(p.clone()).await {
        store_log::event("error", "remote", &format!("could not start the connection: {e}"));
        send(&p.session_id, "ended", json!({"reason": format!("the store PC could not start: {e}")})).await;
        stop("could not start", false).await;
    }
    Ok(())
}

/// The cashier pressed End.
#[tauri::command]
pub async fn remote_end() -> Result<(), String> {
    stop("the store ended the session", true).await;
    Ok(())
}

async fn connect(p: Pending) -> Result<(), String> {
    let mut media = MediaEngine::default();
    media.register_default_codecs().map_err(|e| e.to_string())?;
    let registry = register_default_interceptors(Registry::new(), &mut media).map_err(|e| e.to_string())?;
    let rtc = APIBuilder::new().with_media_engine(media).with_interceptor_registry(registry).build();
    let pc = Arc::new(rtc.new_peer_connection(RTCConfiguration { ice_servers: p.ice.clone(), ..Default::default() })
        .await.map_err(|e| e.to_string())?);

    let track = Arc::new(TrackLocalStaticSample::new(
        RTCRtpCodecCapability {
            mime_type: MIME_TYPE_H264.to_owned(),
            clock_rate: 90000,
            sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f".to_owned(),
            ..Default::default()
        },
        "screen".to_owned(),
        "siri-remote".to_owned(),
    ));
    let sender = pc.add_track(Arc::clone(&track) as Arc<dyn TrackLocal + Send + Sync>).await.map_err(|e| e.to_string())?;
    let keyframe = Arc::new(AtomicBool::new(true));
    {
        // the admin's browser asks for a full picture when it lost one (PLI/FIR): send one
        let keyframe = keyframe.clone();
        tokio::spawn(async move {
            while let Ok((packets, _)) = sender.read_rtcp().await {
                if packets.iter().any(|p| {
                    p.as_any().is::<webrtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication>()
                        || p.as_any().is::<webrtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest>()
                }) {
                    keyframe.store(true, Ordering::Relaxed);
                }
            }
        });
    }

    let input = pc.create_data_channel("input", None).await.map_err(|e| e.to_string())?;
    input.on_message(Box::new(|msg: DataChannelMessage| {
        if let Ok(v) = serde_json::from_slice::<Value>(&msg.data) {
            crate::remote_screen::inject(&v);
        }
        Box::pin(async {})
    }));

    // the tools: shortcuts, typing, files, PC info, printers, chat, quality, screen (remote_tools.rs)
    let tools = pc.create_data_channel("tools", None).await.map_err(|e| e.to_string())?;
    tools.on_open(Box::new(|| Box::pin(async { crate::remote_tools::reply(crate::remote_tools::hello()).await })));
    tools.on_message(Box::new(|msg: DataChannelMessage| {
        let v = serde_json::from_slice::<Value>(&msg.data).ok();
        Box::pin(async move {
            if let Some(v) = v {
                tokio::spawn(crate::remote_tools::on_message(v));
            }
        })
    }));
    crate::remote_tools::set_channel(Some(tools));

    let stop_flag = Arc::new(AtomicBool::new(false));
    {
        let (sid, admin, track, keyframe, stop_flag) =
            (p.session_id.clone(), p.admin_name.clone(), track.clone(), keyframe.clone(), stop_flag.clone());
        let started = Arc::new(AtomicBool::new(false));
        pc.on_peer_connection_state_change(Box::new(move |s: RTCPeerConnectionState| {
            let (sid, admin, track, keyframe, stop_flag, started) =
                (sid.clone(), admin.clone(), track.clone(), keyframe.clone(), stop_flag.clone(), started.clone());
            Box::pin(async move {
                store_log::event("info", "remote", &format!("connection: {s}"));
                match s {
                    RTCPeerConnectionState::Connected if !started.swap(true, Ordering::Relaxed) => {
                        store_log::event("info", "remote", &format!("connected to {admin} (session {sid})"));
                        send(&sid, "live", json!({})).await;
                        state("live", &admin, "");
                        stream(track, keyframe, stop_flag);
                    }
                    RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => {
                        let mine = ACTIVE.lock().await.as_ref().map(|a| a.session_id == sid).unwrap_or(false);
                        if mine {
                            let why = if s == RTCPeerConnectionState::Failed { "the connection was lost" } else { "closed" };
                            tokio::spawn(async move { stop(why, true).await });
                        }
                    }
                    _ => {}
                }
            })
        }));
    }

    pc.on_ice_connection_state_change(Box::new(|s| {
        store_log::event("info", "remote", &format!("ice: {s}"));
        Box::pin(async {})
    }));

    *ACTIVE.lock().await = Some(Active { session_id: p.session_id.clone(), admin_name: p.admin_name.clone(),
                                         pc: pc.clone(), stop: stop_flag });

    let offer = pc.create_offer(None).await.map_err(|e| e.to_string())?;
    let mut gathered = pc.gathering_complete_promise().await;
    pc.set_local_description(offer).await.map_err(|e| e.to_string())?;
    // all the ways to reach this PC in one message (no trickling). The local and public (STUN) addresses come in
    // well under a second; some network cards never "finish", so 3 s is the cap.
    let _ = tokio::time::timeout(Duration::from_secs(3), gathered.recv()).await;
    let local = pc.local_description().await.ok_or("no local description")?;
    let candidates = local.sdp.lines().filter(|l| l.starts_with("a=candidate")).count();
    store_log::event("info", "remote", &format!("offer ready with {candidates} ways to reach this PC"));
    // This PC starts the encryption handshake (DTLS client): the browser then answers "passive". As the DTLS
    // server, webrtc-rs failed the handshake with current Chrome right after the two sides found each other.
    let sdp = local.sdp.replace("a=setup:actpass", "a=setup:active");
    send(&p.session_id, "offer", json!({"sdp": sdp})).await;
    Ok(())
}

/// Capture -> H.264 -> the video track, on its own thread, until `stop`.
fn stream(track: Arc<TrackLocalStaticSample>, keyframe: Arc<AtomicBool>, stop: Arc<AtomicBool>) {
    let rt = tokio::runtime::Handle::current();
    std::thread::spawn(move || {
        #[cfg(target_os = "windows")]
        {
            use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, UsageType};
            use openh264::formats::{BgraSliceU8, YUVBuffer};
            use openh264::OpenH264API;

            // the admin's choice of screen and quality (remote_tools.rs); a change starts the encoder over
            let wanted = || (crate::remote_screen::current_monitor(),
                             crate::remote_tools::QUALITY.load(Ordering::Relaxed));
            let make = |monitor, quality: u8| -> Result<(crate::remote_screen::Capturer, Encoder, YUVBuffer), String> {
                let (max_w, fps, bps) = crate::remote_tools::quality_settings(quality);
                let cap = crate::remote_screen::Capturer::for_monitor(monitor, max_w)?;
                let cfg = EncoderConfig::new()
                    .bitrate(BitRate::from_bps(bps))
                    .max_frame_rate(FrameRate::from_hz(fps))
                    .usage_type(UsageType::ScreenContentRealTime);
                let enc = Encoder::with_api_config(OpenH264API::from_source(), cfg).map_err(|e| e.to_string())?;
                let yuv = YUVBuffer::new(cap.size.0 as usize, cap.size.1 as usize);
                Ok((cap, enc, yuv))
            };
            let mut now = wanted();
            let (mut cap, mut enc, mut yuv) = match make(now.0, now.1) {
                Ok(x) => x,
                Err(e) => {
                    store_log::event("error", "remote", &format!("screen capture could not start: {e}"));
                    return;
                }
            };
            store_log::event("info", "remote", &format!("sending the screen {:?} as {:?}", cap.screen, cap.size));
            let mut picked_index = crate::remote_screen::CURRENT_MONITOR.load(Ordering::Relaxed);
            let mut n: u32 = 0;
            let mut every = Duration::from_secs_f32(1.0 / crate::remote_tools::quality_settings(now.1).1);
            while !stop.load(Ordering::Relaxed) {
                let t0 = Instant::now();
                // another screen or quality was picked, or the screen changed (resolution, a projector): start over
                let q = crate::remote_tools::QUALITY.load(Ordering::Relaxed);
                let screen_changed = n % 20 == 0 && wanted().0 != now.0;
                let picked = q != now.1 || crate::remote_screen::CURRENT_MONITOR.load(Ordering::Relaxed) != picked_index;
                if screen_changed || picked {
                    now = wanted();
                    picked_index = crate::remote_screen::CURRENT_MONITOR.load(Ordering::Relaxed);
                    if let Ok(x) = make(now.0, now.1) {
                        (cap, enc, yuv) = x;
                        every = Duration::from_secs_f32(1.0 / crate::remote_tools::quality_settings(now.1).1);
                        keyframe.store(true, Ordering::Relaxed);
                        store_log::event("info", "remote", &format!("now sending {:?} as {:?} ({})", cap.screen, cap.size,
                                                                    crate::remote_tools::quality_name(now.1)));
                    }
                }
                let (w, h) = (cap.size.0 as usize, cap.size.1 as usize);
                yuv.read_bgra8(BgraSliceU8::new(cap.grab(), (w, h)));
                if keyframe.swap(false, Ordering::Relaxed) || n % KEYFRAME_EVERY == 0 {
                    enc.force_intra_frame();
                }
                match enc.encode(&yuv) {
                    Ok(bits) => {
                        let data = bits.to_vec();
                        if !data.is_empty() {
                            let sample = Sample { data: data.into(), duration: every, timestamp: SystemTime::now(),
                                                  ..Default::default() };
                            if rt.block_on(track.write_sample(&sample)).is_err() {
                                break;
                            }
                        }
                    }
                    Err(e) => store_log::event("warn", "remote", &format!("a picture was not encoded: {e}")),
                }
                n = n.wrapping_add(1);
                if let Some(rest) = every.checked_sub(t0.elapsed()) {
                    std::thread::sleep(rest);
                }
            }
        }
        #[cfg(not(target_os = "windows"))]
        let _ = (track, keyframe, stop, rt);
    });
}

/// End the session here (and tell siri-api when `tell`): the picture stops, the connection closes, the banner goes.
async fn stop(reason: &str, tell: bool) {
    let taken = ACTIVE.lock().await.take();
    crate::remote_tools::set_channel(None);
    if let Some(a) = taken {
        a.stop.store(true, Ordering::Relaxed);
        let _ = a.pc.close().await;
        if tell {
            send(&a.session_id, "ended", json!({"reason": reason})).await;
        }
        store_log::event("info", "remote", &format!("session {} with {} ended: {reason}", a.session_id, a.admin_name));
    }
    state("idle", "", reason);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ice_servers_are_read_in_both_shapes_with_a_default() {
        let v = json!([{"urls": "stun:a:1"}, {"urls": ["turn:b:2", "turn:c:3"], "username": "u", "credential": "p"}, {"x": 1}]);
        let ice = ice_from(&v);
        assert_eq!(ice.len(), 2);
        assert_eq!(ice[0].urls, vec!["stun:a:1".to_string()]);
        assert_eq!((ice[1].urls.len(), ice[1].username.as_str(), ice[1].credential.as_str()), (2, "u", "p"));
        assert_eq!(ice_from(&Value::Null)[0].urls, vec!["stun:stun.l.google.com:19302".to_string()]);
    }

    /// The whole picture path without a network: capture the real screen, encode it, and check it is H.264
    /// (starts with a start code, has an SPS/PPS/IDR on the first picture).
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore]
    fn live_a_screen_picture_becomes_h264() {
        use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, UsageType};
        use openh264::formats::{BgraSliceU8, YUVBuffer};
        use openh264::OpenH264API;
        let mut cap = crate::remote_screen::Capturer::new().unwrap();
        let (w, h) = (cap.size.0 as usize, cap.size.1 as usize);
        let cfg = EncoderConfig::new().bitrate(BitRate::from_bps(BITRATE)).max_frame_rate(FrameRate::from_hz(10.0))
            .usage_type(UsageType::ScreenContentRealTime);
        let mut enc = Encoder::with_api_config(OpenH264API::from_source(), cfg).unwrap();
        let mut yuv = YUVBuffer::new(w, h);
        let t = Instant::now();
        let mut out = Vec::new();
        for i in 0..10 {
            yuv.read_bgra8(BgraSliceU8::new(cap.grab(), (w, h)));
            if i == 0 {
                enc.force_intra_frame();
            }
            out.push(enc.encode(&yuv).unwrap().to_vec());
        }
        let first = &out[0];
        assert!(first.starts_with(&[0, 0, 0, 1]) || first.starts_with(&[0, 0, 1]), "Annex-B start code");
        let types: Vec<u8> = openh264::nal_units(first).map(|n| {
            let skip = if n.starts_with(&[0, 0, 0, 1]) { 4 } else { 3 };
            n[skip] & 0x1f
        }).collect();
        assert!(types.contains(&7) && types.contains(&8) && types.contains(&5), "SPS, PPS and IDR: {types:?}");
        eprintln!("{w}x{h}: 10 pictures in {:?}; first {} bytes, then {:?}", t.elapsed(), first.len(),
                  out[1..].iter().map(Vec::len).collect::<Vec<_>>());
    }
}
