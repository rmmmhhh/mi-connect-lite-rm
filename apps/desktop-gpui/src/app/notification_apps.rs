use super::*;
use gpui::StatefulInteractiveElement;
use mc_core::notification::{
    NotificationAppEntry, NotificationSubscriptionConfig, PhoneAppSelection, is_valid_package_name,
};
use std::sync::mpsc::{Receiver, TryRecvError};

pub(super) struct AppEditor {
    pub(super) id: String,
    name: String,
    pub(super) apps: Vec<NotificationAppEntry>,
    defaults: NotificationSubscriptionConfig,
    recent: Option<Receiver<Option<Vec<mc_daemon::native_mirror::PhoneApp>>>>,
    hint: String,
}

impl AppEditor {
    pub(super) fn poll(&mut self) -> bool {
        let Some(rx) = &self.recent else { return false };
        let result = rx.try_recv();
        if matches!(result, Err(TryRecvError::Empty)) {
            return false;
        }
        self.recent = None;
        self.hint = if let Ok(Some(recent)) = result {
            let old = self.apps.len();
            for app in recent {
                if is_valid_package_name(&app.package)
                    && !self.apps.iter().any(|a| a.package == app.package)
                {
                    self.apps.push(NotificationAppEntry {
                        name: (!app.name.is_empty()).then_some(app.name),
                        package: app.package,
                        enabled: false,
                    });
                }
            }
            format!("新增 {} 个最近应用，默认未勾选", self.apps.len() - old)
        } else {
            "读取失败，请确认设备在线并已解锁".into()
        };
        true
    }
}

impl RootView {
    pub(super) fn edit_notification_apps(
        &mut self,
        id: String,
        name: String,
        cx: &mut Context<Self>,
    ) {
        let defaults = if SERVICE_ENABLED.load(Ordering::SeqCst) {
            match mc_core::notification::load_or_init_config(
                &mc_daemon::receive_probe::notification_config_path(),
            ) {
                Ok(cfg) => cfg,
                Err(_) => {
                    self.banner = Some(Banner::error("无法读取默认通知名单，请检查配置文件"));
                    cx.notify();
                    return;
                }
            }
        } else {
            NotificationSubscriptionConfig::default()
        };
        let mut apps = self
            .settings
            .notification_profiles
            .config_for(&id, &defaults)
            .apps
            .clone();
        let mut seen = std::collections::HashSet::new();
        for app in &mut apps {
            app.package = app.package.trim().to_owned();
        }
        apps.retain(|app| is_valid_package_name(&app.package) && seen.insert(app.package.clone()));
        for mut app in defaults
            .apps
            .iter()
            .cloned()
            .chain(mc_core::notification::default_notification_app_entries())
        {
            app.package = app.package.trim().to_owned();
            if is_valid_package_name(&app.package) && seen.insert(app.package.clone()) {
                app.enabled = false;
                apps.push(app);
            }
        }
        let hint = if self.settings.notification_sources.includes(&id) {
            "勾选要同步的应用，未安装的应用会被手机跳过".to_owned()
        } else {
            "此设备未勾选，保存后请在设备列表中启用".to_owned()
        };
        self.notification_editor = Some(AppEditor {
            id,
            name,
            apps,
            defaults,
            recent: None,
            hint,
        });
        self.app_search
            .update(cx, |input, cx| input.set_text("", cx));
        self.scroll_handle("notif-app-scroll")
            .set_offset(gpui::point(px(0.), px(0.)));
        cx.notify();
    }

    fn import_notification_apps(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = &self.notification_editor else {
            return;
        };
        if draft.recent.is_some() || !SERVICE_ENABLED.load(Ordering::SeqCst) {
            return;
        }
        let opts = self
            .peers
            .iter()
            .find(|p| p.same_account && p.did.eq_ignore_ascii_case(&draft.id))
            .and_then(|p| self.build_mirror_options(p));
        let Some(draft) = self.notification_editor.as_mut() else {
            return;
        };
        if let Some(options) = opts {
            let (tx, rx) = std::sync::mpsc::channel();
            draft.recent = Some(rx);
            draft.hint = "正在读取这台设备最近使用的应用…".into();
            std::thread::spawn(move || {
                let _ = tx.send(mc_daemon::native_mirror::query_recent(&options).ok());
            });
        } else {
            draft.hint = "设备离线，请先在互传页刷新".into();
        }
        cx.notify();
    }

    pub(super) fn save_notification_apps(&mut self, reset: bool, cx: &mut Context<Self>) {
        let Some(draft) = &self.notification_editor else {
            return;
        };
        let mut next = self.settings.clone();
        let id = draft.id.clone();
        if reset {
            next.notification_profiles.0.remove(&id);
        } else {
            next.notification_profiles.0.insert(
                id.clone(),
                PhoneAppSelection {
                    device_name: draft.name.clone(),
                    apps: draft.apps.clone(),
                },
            );
        }
        if SERVICE_ENABLED.load(Ordering::SeqCst) && next.try_save().is_err() {
            self.banner = Some(Banner::error("无法保存通知应用设置，请重试"));
            cx.notify();
            return;
        }
        let config = next.notification_profiles.config_for(&id, &draft.defaults);
        let count = config.enabled_packages().len();
        let message = if reset {
            format!("{} 已恢复默认名单", draft.name)
        } else if count == 0 {
            format!("{} 不再同步任何应用通知", draft.name)
        } else {
            format!("{} · 已勾选 {count} 个应用", draft.name)
        };
        if self.settings.notification_profiles != next.notification_profiles {
            self.settings = next;
            self.notification_states.remove(&id);
            self.notification_sync = NotificationSync::default();
            if self.service.is_running()
                && !self
                    .service
                    .set_notification_profiles(self.settings.notification_profiles.clone())
            {
                self.restart_service();
            }
        }
        self.notification_editor = None;
        self.banner = Some(Banner::transient("已保存", message));
        cx.notify();
    }

    pub(super) fn render_notification_apps(
        &self,
        draft: &AppEditor,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let query = self.app_search.read(cx).text().trim().to_owned();
        let needle = query.to_lowercase();
        let count = draft.apps.iter().filter(|a| a.enabled).count();
        let mut rows = Vec::new();
        let mut visible = Vec::new();
        for (idx, app) in draft.apps.iter().enumerate() {
            let name = app
                .name
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| draft.defaults.display_name_for(&app.package));
            if !name.to_lowercase().contains(&needle)
                && !app.package.to_lowercase().contains(&needle)
            {
                continue;
            }
            visible.push(idx);
            let key = format!("notif-app-{}", app.package);
            let checked = app.enabled;
            let mut check = div()
                .size(px(18.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .border_1()
                .border_color(argb(if checked {
                    p.accent
                } else {
                    p.control_strong_stroke
                }))
                .bg(argb(if checked { p.accent } else { p.control_alt }));
            if checked {
                check = check.child(ui::icon(ui::Icon::Checkmark, 13., p.on_accent, true));
            }
            let hover = p.subtle_hover;
            rows.push(
                div()
                    .id(SharedString::from(key.clone()))
                    .debug_selector(move || key.clone())
                    .w_full()
                    .h(px(54.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(11.))
                    .px(px(12.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(argb(if checked { p.accent } else { p.card_stroke }))
                    .bg(argb(if checked { p.attention_bg } else { p.layer }))
                    .cursor_pointer()
                    .hover(move |s| s.bg(argb(hover)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(app) = this
                            .notification_editor
                            .as_mut()
                            .and_then(|d| d.apps.get_mut(idx))
                        {
                            app.enabled = !app.enabled;
                        }
                        cx.notify();
                    }))
                    .child(check)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .line_height(px(20.))
                                    .text_ellipsis()
                                    .child(name),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .text_color(argb(p.text_secondary))
                                    .text_ellipsis()
                                    .child(app.package.clone()),
                            ),
                    )
                    .into_any_element(),
            );
        }
        // Keep the search and actions fixed while pairs of apps scroll below.
        let mut pairs = Vec::new();
        let mut cells = rows.into_iter();
        while let Some(first) = cells.next() {
            let cell = |item| div().flex_1().min_w(px(0.)).children(item);
            pairs.push(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(cell(Some(first)))
                    .child(cell(cells.next()))
                    .into_any_element(),
            );
        }
        let mut rows = pairs;
        if rows.is_empty() {
            rows.push(
                div()
                    .p(px(12.))
                    .text_size(px(13.))
                    .child("没有匹配的应用，可读取手机最近应用或输入完整包名")
                    .into_any_element(),
            );
            if query.contains('.')
                && is_valid_package_name(&query)
                && query.split('.').all(|s| !s.is_empty())
            {
                rows.push(ui::button(
                    "notif-add",
                    "添加并勾选此包名",
                    ui::ButtonVariant::Standard,
                    p,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.notification_editor.as_mut() {
                            d.apps.push(NotificationAppEntry {
                                package: query.clone(),
                                name: None,
                                enabled: true,
                            });
                        }
                        cx.notify();
                    }),
                ));
            }
        }
        let mut actions = div().flex().items_center().gap(px(3.));
        for (key, label, enabled) in [
            ("notif-select-all", "全选", true),
            ("notif-select-none", "清空", false),
        ] {
            let indices = visible.clone();
            actions = actions.child(ui::hyperlink_button(
                key.into(),
                None,
                label,
                !indices.is_empty(),
                p,
                cx.listener(move |this, _, _, cx| {
                    if let Some(d) = this.notification_editor.as_mut() {
                        for &idx in &indices {
                            if let Some(app) = d.apps.get_mut(idx) {
                                app.enabled = enabled;
                            }
                        }
                    }
                    cx.notify();
                }),
            ));
        }
        let header = div()
            .flex()
            .flex_col()
            .px(px(ui::PAGE_PAD))
            .pt(px(14.))
            .pb(px(4.))
            .gap(px(6.))
            .flex_shrink_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(ui::icon(
                        ui::device_icon(&draft.name),
                        18.,
                        p.accent_text,
                        false,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_ellipsis()
                            .text_size(px(16.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(format!("{} · 通知应用", draft.name)),
                    )
                    .child(
                        div()
                            .text_color(argb(p.accent_text))
                            .text_size(px(13.))
                            .child(format!("已选 {count} / {}", draft.apps.len())),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(argb(p.text_secondary))
                    .child(draft.hint.clone()),
            )
            .child(self.app_search.clone())
            .child(actions.child(div().flex_1()).child(ui::hyperlink_button(
                "notif-import".into(),
                Some(ui::Icon::ArrowClockwise),
                if draft.recent.is_some() {
                    "读取中…"
                } else {
                    "读取最近应用"
                },
                draft.recent.is_none(),
                p,
                cx.listener(|this, _, _, cx| this.import_notification_apps(cx)),
            )));
        let footer = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(ui::hyperlink_button(
                "notif-default".into(),
                None,
                "恢复默认",
                true,
                p,
                cx.listener(|this, _, _, cx| this.save_notification_apps(true, cx)),
            ))
            .child(div().flex_1())
            .child(ui::button(
                "notif-cancel",
                "取消",
                ui::ButtonVariant::Standard,
                p,
                cx.listener(|this, _, _, cx| {
                    this.notification_editor = None;
                    cx.notify();
                }),
            ))
            .child(ui::button(
                "notif-save",
                "保存",
                ui::ButtonVariant::Accent,
                p,
                cx.listener(|this, _, _, cx| this.save_notification_apps(false, cx)),
            ));
        div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .child(header)
            .child(self.scroll_page(
                "notif-app-scroll",
                rows,
                Some(footer.into_any_element()),
                p,
                cx,
            ))
            .into_any_element()
    }
}
