//! One application display shares the main control channel, but owns its WFD worker.
use super::{
    Arc, AtomicBool, AudioAccessUnit, ChannelClient, DragBridgeOp, Duration, HANDSHAKE_TIMEOUT,
    Instant, MSG_SCREEN_ACTION, MSG_SCREEN_CONFIG_CHANGED, MirrorController, MirrorInputCommand,
    MirrorOptions, MirrorStateEvent, Ordering, ProtoScreenAction, ProtoScreenConfigurationChanged,
    ScreenActionKind, ScreenConfiguration, SocketAddr, VideoAccessUnit, WfdConfig, WfdEvent,
    dispatch_input, drag_bridge_op_for, fresh_session_id, mpsc, run_wfd_client_with_refresh,
    send_control,
};
use mc_core::mirror::{AppDisplayScale, AppViewport, initial_app_viewport, normalize_app_viewport};
use mc_mirror::wire::{MSG_REQUEST_APP_SCREEN, RequestAppScreen};

pub(super) struct Subscreen {
    session: u64,
    screen: Option<u32>,
    retry_at: Option<Instant>,
    landscape: Option<bool>,
    viewport: AppViewport,
    package: String,
    stop: Arc<AtomicBool>,
    input: mpsc::Receiver<MirrorInputCommand>,
    config: mpsc::Sender<ProtoScreenConfigurationChanged>,
    state: Arc<dyn Fn(MirrorStateEvent) + Send + Sync>,
}

impl Drop for Subscreen {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn open_request(session: u64, package: &str, viewport: AppViewport) -> (u8, Vec<u8>) {
    if !package.is_empty() {
        return (
            MSG_REQUEST_APP_SCREEN,
            RequestAppScreen::application_with_density(
                package,
                None,
                viewport.width,
                viewport.height,
                viewport.density,
            )
            .encode(),
        );
    }
    (
        MSG_SCREEN_ACTION,
        ProtoScreenAction {
            session_id: session,
            action: ScreenActionKind::SwitchTaskToNewScreen as u32,
            width: viewport.width,
            height: viewport.height,
            density: viewport.density,
            is_support_display_adjust: true,
            ..Default::default()
        }
        .encode(),
    )
}

fn close_request(session: u64, screen_id: u32) -> Vec<u8> {
    // Subscreens with an assigned `screen_id` are virtual displays created for
    // an app window; send `DestroyScreen` (5) so HyperOS tears down the display
    // and its DPI/density state instead of merely hiding it with `CloseScreen`.
    ProtoScreenAction {
        session_id: session,
        screen_id,
        action: if screen_id != 0 {
            ScreenActionKind::DestroyScreen as u32
        } else {
            ScreenActionKind::CloseScreen as u32
        },
        ..Default::default()
    }
    .encode()
}

impl Subscreen {
    pub(super) fn owns_screen(&self, screen_id: u32) -> bool {
        screen_id != 0 && self.screen == Some(screen_id)
    }

    pub(super) fn emit_state(&self, event: MirrorStateEvent) {
        (self.state)(event);
    }

    pub(super) fn poll(
        slot: &mut Option<Self>,
        requests: &mpsc::Receiver<Self>,
        channel: &mut ChannelClient,
    ) -> Result<Vec<DragBridgeOp>, Box<dyn std::error::Error>> {
        let mut drag_ops = Vec::new();
        if let Some(child) = slot {
            if child.stop.load(Ordering::Relaxed) {
                if let Some(id) = child.screen {
                    let close = close_request(child.session, id);
                    send_control(channel, MSG_SCREEN_ACTION, &close)?;
                }
                *slot = None;
            } else if let Some(id) = child.screen {
                for _ in 0..64 {
                    let Ok(cmd) = child.input.try_recv() else {
                        break;
                    };
                    if let MirrorInputCommand::ResizeApplication {
                        width,
                        height,
                        density,
                    } = cmd
                    {
                        let (kind, data) = child.resize_request(id, width, height, density);
                        eprintln!(
                            "-> mirror application resize screen={id} {}x{} dpi={} type={kind}",
                            child.viewport.width, child.viewport.height, child.viewport.density
                        );
                        send_control(channel, kind, &data)?;
                    } else {
                        if let MirrorInputCommand::Drag {
                            session_id,
                            action,
                            files,
                            ..
                        } = &cmd
                            && let Some(op) = drag_bridge_op_for(id, *session_id, *action, files)
                        {
                            drag_ops.push(op);
                        }
                        dispatch_input(channel, child.session, id, &cmd)?;
                    }
                }
            } else if child.retry_at.is_some_and(|time| Instant::now() >= time) {
                child.retry_at = None;
                child.request_display(channel)?;
            }
        }
        if slot.is_none()
            && let Ok(mut child) = requests.try_recv()
            && !child.stop.load(Ordering::Relaxed)
        {
            child.request_display(channel)?;
            child.retry_at = Some(Instant::now() + Duration::from_secs(3));
            *slot = Some(child);
        }
        Ok(drag_ops)
    }

    fn resize_request(&mut self, id: u32, width: u32, height: u32, density: u32) -> (u8, Vec<u8>) {
        let viewport = normalize_app_viewport(width, height, density);
        let orientation_changed = self.landscape != Some(viewport.width > viewport.height);
        self.viewport = viewport;

        // On Xiaomi HyperOS, RequestAppScreen(Resize) toggles between built-in landscape/portrait
        // presets (3048x2032 / 1352x2032) and snaps landscape density switches back to portrait.
        // Only send RequestAppScreen on genuine orientation flips; always use
        // ProtoScreenAction::Resize (type 12) for same-orientation viewport and density updates.
        if orientation_changed {
            return (
                MSG_REQUEST_APP_SCREEN,
                RequestAppScreen::application(
                    &self.package,
                    Some(id),
                    viewport.width,
                    viewport.height,
                )
                .encode(),
            );
        }
        let request = ProtoScreenAction {
            session_id: self.session,
            screen_id: id,
            action: ScreenActionKind::Resize as u32,
            width: viewport.width,
            height: viewport.height,
            density: viewport.density,
            is_support_display_adjust: true,
            ..Default::default()
        };
        (MSG_SCREEN_ACTION, request.encode())
    }

    fn request_display(
        &self,
        channel: &mut ChannelClient,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (kind, body) = open_request(self.session, &self.package, self.viewport);
        eprintln!(
            "-> mirror application request type={kind} {}x{} dpi={}",
            self.viewport.width, self.viewport.height, self.viewport.density
        );
        send_control(channel, kind, &body)
    }

    pub(super) fn accepts(&self, cfg: &ProtoScreenConfigurationChanged, main_id: u32) -> bool {
        if cfg.screen_id == main_id {
            return false;
        }
        if cfg.screen_id == 0 {
            return cfg.session_id == self.session;
        }
        if let Some(bound) = self.screen {
            return cfg.screen_id == bound;
        }
        // Xiaomi 16 sends a new session (or none) for the sole pending display.
        // Bind only on creation, never on a late focus or hide notification.
        cfg.session_id == self.session
            || (cfg.configuration == ScreenConfiguration::OnCreate as u32
                && u16::try_from(cfg.port).is_ok_and(|port| port != 0))
    }

    pub(super) fn configure(
        &mut self,
        channel: &mut ChannelClient,
        cfg: ProtoScreenConfigurationChanged,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if cfg.configuration == ScreenConfiguration::OnCreate as u32 && cfg.session_id != 0 {
            self.session = cfg.session_id;
        }
        if cfg.configuration == ScreenConfiguration::PrepareCheck as u32 {
            let prep = ProtoScreenAction {
                session_id: self.session,
                screen_id: cfg.screen_id,
                action: ScreenActionKind::PrepareResult as u32,
                width: self.viewport.width,
                height: self.viewport.height,
                density: self.viewport.density,
                prepare_result: 1,
                is_support_display_adjust: true,
                ..Default::default()
            };
            send_control(channel, MSG_SCREEN_ACTION, &prep.encode())?;
        }
        if cfg.ack {
            let ack = ProtoScreenConfigurationChanged {
                session_id: self.session,
                screen_id: cfg.screen_id,
                configuration: cfg.configuration,
                ack: true,
                ..Default::default()
            };
            send_control(channel, MSG_SCREEN_CONFIG_CHANGED, &ack.encode())?;
        }
        if cfg.width > 0 && cfg.height > 0 {
            self.landscape = Some(cfg.width > cfg.height);
        }
        if !cfg.app_id.is_empty() {
            self.package.clone_from(&cfg.app_id);
        }
        if cfg.screen_id != 0 {
            self.screen = Some(cfg.screen_id);
        }
        if cfg.configuration == ScreenConfiguration::OnHide as u32 {
            self.stop.store(true, Ordering::Relaxed);
        } else if let Some(id) = self.screen {
            let mut update = cfg;
            update.screen_id = id;
            let _ = self.config.send(update);
        }
        Ok(())
    }
}

impl MirrorController {
    /// Asks the connected phone to move its current task (empty package) or open a package
    /// using the default tablet-like virtual display viewport.
    /// The returned controller owns the callback lifetime and only targets the new display.
    pub fn open_window(
        &self,
        package: String,
        video: impl Fn(VideoAccessUnit) + Send + Sync + 'static,
        audio: impl Fn(AudioAccessUnit) + Send + Sync + 'static,
        state: impl Fn(MirrorStateEvent) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        self.open_window_with_viewport(
            package,
            initial_app_viewport(AppDisplayScale::default()),
            video,
            audio,
            state,
        )
    }

    /// Asks the connected phone to move its current task (empty package) or open a package
    /// with an explicit initial virtual display viewport and density.
    pub fn open_window_with_viewport(
        &self,
        package: String,
        viewport: AppViewport,
        video: impl Fn(VideoAccessUnit) + Send + Sync + 'static,
        audio: impl Fn(AudioAccessUnit) + Send + Sync + 'static,
        state: impl Fn(MirrorStateEvent) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let requests = self.windows.as_ref().ok_or("请从主投屏窗口打开应用")?;
        let (input_tx, input) = mpsc::channel();
        let (config, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let session = fresh_session_id();
        let viewport = normalize_app_viewport(viewport.width, viewport.height, viewport.density);
        let state: Arc<dyn Fn(MirrorStateEvent) + Send + Sync> = Arc::new(state);
        let child = Subscreen {
            session,
            screen: None,
            retry_at: None,
            landscape: None,
            viewport,
            package,
            stop: stop.clone(),
            input,
            config,
            state: Arc::clone(&state),
        };
        requests.send(child).map_err(|_| "主投屏已断开")?;
        let peer = self.peer;
        let flag = stop.clone();
        let join = std::thread::Builder::new()
            .name("mcl-app-window".into())
            .spawn(move || {
                let result = stream(peer, &rx, &flag, video, audio, &|ev| state(ev));
                eprintln!("<- mirror application ended: {result:?}");
                flag.store(true, Ordering::Relaxed);
                state(MirrorStateEvent::Stopped {
                    reason: result.err().unwrap_or_else(|| "stopped".into()),
                });
            })
            .map_err(|e| {
                stop.store(true, Ordering::Relaxed);
                e.to_string()
            })?;
        Ok(Self {
            stop,
            input_tx,
            join: Some(join),
            windows: None,
            peer,
        })
    }
}

fn stream(
    mut peer: SocketAddr,
    rx: &mpsc::Receiver<ProtoScreenConfigurationChanged>,
    stop: &AtomicBool,
    video: impl Fn(VideoAccessUnit),
    audio: impl Fn(AudioAccessUnit),
    state: &impl Fn(MirrorStateEvent),
) -> Result<(), String> {
    let start = Instant::now();
    let mut cfg = loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        if start.elapsed() > HANDSHAKE_TIMEOUT {
            return Err("未收到应用窗口，请确认手机支持该应用分屏并已授权".into());
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(cfg) if cfg.port != 0 => break cfg,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err("主投屏已断开".into()),
            _ => {}
        }
    };
    peer.set_port(u16::try_from(cfg.port).map_err(|_| "无效视频端口")?);
    state(MirrorStateEvent::Configured {
        session_id: cfg.session_id,
        screen_id: cfg.screen_id,
        width: cfg.width,
        height: cfg.height,
        mirror_port: cfg.port,
        is_landscape: cfg.is_landscape,
    });
    let wfd = WfdConfig {
        server: peer,
        connect_timeout: Duration::from_secs(5),
        prefer_tcp_interleaved: false,
        auth_key: None,
        preferred_video_size: None,
        emit_raw_ts: false,
    };
    let mut last = None;
    run_wfd_client_with_refresh(&wfd, stop, &AtomicBool::new(false), |event| match event {
        WfdEvent::Video(au) => {
            for change in rx.try_iter() {
                if change.width > 0 && change.height > 0 {
                    cfg.width = change.width;
                    cfg.height = change.height;
                }
            }
            let current = (cfg.width, cfg.height, au.codec);
            if last != Some(current) {
                last = Some(current);
                eprintln!(
                    "<- mirror application video {}x{} {:?}",
                    cfg.width, cfg.height, au.codec
                );
                let codec = match au.codec {
                    mc_mirror::ts_demux::VideoCodec::H264 => "h264",
                    mc_mirror::ts_demux::VideoCodec::Hevc => "hevc",
                };
                state(MirrorStateEvent::Streaming {
                    width: cfg.width,
                    height: cfg.height,
                    codec: codec.into(),
                });
            }
            video(au);
        }
        WfdEvent::Audio(au) => audio(au),
        _ => {}
    })
    .map_err(|e| e.to_string())
}

/// Serializable application metadata for the native picker.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PhoneApp {
    /// Human-readable application label from the phone.
    pub name: String,
    /// Android package name (e.g. `com.tencent.mm`).
    pub package: String,
    /// Base64-encoded PNG icon bytes.
    pub icon: String,
}

/// Queries a phone's recent applications without sending an open-screen action.
pub fn query_recent(options: &MirrorOptions) -> Result<Vec<PhoneApp>, Box<dyn std::error::Error>> {
    use mc_mirror::wire::{MSG_RECENT_APPS, SERVICE_RECENT_APPS, decode_envelope, recent_apps};
    use mc_proto::channel::ChannelPayload;
    let start = Instant::now();
    let deadline = start + Duration::from_secs(6);
    let bundle = options.identity_bundle.as_ref().ok_or("需要同账号认证")?;
    let (mut primary, mut channel, _, tx, _shared_mesh) = super::negotiate_service_channel(
        options.identity,
        &options.name,
        options.peer,
        SERVICE_RECENT_APPS,
        Some(bundle),
        deadline,
        None,
        false,
    )?;
    let result = (|| {
        std::thread::sleep(Duration::from_millis(80));
        send_control(&mut channel, MSG_RECENT_APPS, &[0x10, 1])?;
        while Instant::now() < deadline {
            let _ = primary.tick()?;
            for raw in channel.poll_raw()? {
                let Some(
                    ChannelPayload::Bytes(data) | ChannelPayload::Message { payload: data, .. },
                ) = channel.decode_channel_payload(&raw)?
                else {
                    continue;
                };
                if let Ok((MSG_RECENT_APPS, body)) = decode_envelope(&data) {
                    use base64::{Engine as _, engine::general_purpose::STANDARD};
                    return Ok(recent_apps(body)?
                        .into_iter()
                        .map(|app| PhoneApp {
                            name: app.name,
                            package: app.package,
                            icon: STANDARD.encode(app.icon),
                        })
                        .collect());
                }
            }
        }
        Err("读取手机最近应用超时".into())
    })();
    let _ = primary.send(&mc_proto::announce::build_disconnect(tx));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn window_actions_and_routing() {
        let tablet = initial_app_viewport(AppDisplayScale::Tablet);
        let (kind, data) = open_request(42, "", tablet);
        assert_eq!(kind, MSG_SCREEN_ACTION);
        let decoded = ProtoScreenAction::decode(&data).unwrap();
        assert_eq!(decoded.action, 1);
        assert_eq!(decoded.session_id, 42);
        assert_eq!(
            (decoded.width, decoded.height, decoded.density),
            (3040, 2032, 240)
        );
        assert!(decoded.is_support_display_adjust);

        let (app_kind, app_data) = open_request(42, "com.example.app", tablet);
        assert_eq!(app_kind, MSG_REQUEST_APP_SCREEN);
        let app_fields = mc_proto::pb::decode(&app_data).unwrap();
        assert_eq!(mc_proto::pb::varint(&app_fields, 5), Some(3040));
        assert_eq!(mc_proto::pb::varint(&app_fields, 6), Some(2032));
        assert_eq!(mc_proto::pb::varint(&app_fields, 8), Some(240));
        assert_eq!(mc_proto::pb::varint(&app_fields, 11), Some(240));

        let mut child = Subscreen {
            session: 42,
            screen: Some(9),
            retry_at: None,
            landscape: Some(true),
            viewport: tablet,
            package: "com.example.app".into(),
            stop: Arc::default(),
            input: mpsc::channel().1,
            config: mpsc::channel().0,
            state: Arc::new(|_| {}),
        };
        // Same orientation & same density => smooth ProtoScreenAction::Resize preserving density.
        let (kind, bytes) = child.resize_request(9, 2512, 1568, 240);
        assert_eq!(kind, MSG_SCREEN_ACTION);
        let resize = ProtoScreenAction::decode(&bytes).unwrap();
        assert_eq!(
            (
                resize.screen_id,
                resize.width,
                resize.height,
                resize.density
            ),
            (9, 2512, 1568, 240)
        );
        assert_eq!(resize.action, ScreenActionKind::Resize as u32);

        // Changing tier in the same orientation stays on ProtoScreenAction::Resize (type 12)
        // so HyperOS does not snap the display back to its built-in portrait preset.
        let (density_kind, density_bytes) = child.resize_request(9, 3840, 2560, 180);
        assert_eq!(density_kind, MSG_SCREEN_ACTION);
        let density_resize = ProtoScreenAction::decode(&density_bytes).unwrap();
        assert_eq!(
            (
                density_resize.width,
                density_resize.height,
                density_resize.density
            ),
            (3840, 2560, 180)
        );

        // Rotation switches to RequestAppScreen.
        assert_eq!(
            child.resize_request(9, 800, 1200, 180).0,
            MSG_REQUEST_APP_SCREEN
        );
        for (session_id, screen_id, expected) in [
            (42, 0, true),
            (42, 9, true),
            (0, 9, true),
            (42, 1, false),
            (41, 1, false),
            (0, 0, false),
        ] {
            assert_eq!(
                child.accepts(
                    &ProtoScreenConfigurationChanged {
                        session_id,
                        screen_id,
                        ..Default::default()
                    },
                    1
                ),
                expected
            );
        }
        child.screen = None;
        let mut cfg = ProtoScreenConfigurationChanged {
            session_id: 0,
            screen_id: 1,
            port: 7237,
            ..Default::default()
        };
        assert!(child.accepts(&cfg, 0));
        cfg.session_id = 77;
        assert!(child.accepts(&cfg, 0));
        cfg.configuration = ScreenConfiguration::OnHide as u32;
        assert!(!child.accepts(&cfg, 0));
        cfg.screen_id = 0;
        cfg.session_id = 42;
        assert!(!child.accepts(&cfg, 0));
    }

    #[test]
    fn close_request_destroys_assigned_subscreen_only() {
        let destroy = ProtoScreenAction::decode(&close_request(42, 9)).unwrap();
        assert_eq!(destroy.session_id, 42);
        assert_eq!(destroy.screen_id, 9);
        assert_eq!(destroy.action, ScreenActionKind::DestroyScreen as u32);

        let close = ProtoScreenAction::decode(&close_request(42, 0)).unwrap();
        assert_eq!(close.session_id, 42);
        assert_eq!(close.screen_id, 0);
        assert_eq!(close.action, ScreenActionKind::CloseScreen as u32);
    }
}
