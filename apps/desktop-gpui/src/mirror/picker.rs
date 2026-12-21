//! Compact recent-apps picker for the device-card「独立应用」entry.
//!
//! This mirrors macOS `RecentAppsView`: choosing an app opens a standalone app
//! window directly, without first showing (or raising) the phone-screen mirror
//! window. A private background mirror session hosts the subscreen until the
//! phone is streaming and unlocked.

use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    App, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use mc_daemon::native_mirror::{MirrorOptions, PhoneApp, query_recent};

use crate::input::{TextInput, TextInputEvent};
use crate::ui::{self, argb};

/// Handles a chosen package (`""` means app relay) from the picker.
pub type OpenAppCallback = Rc<dyn Fn(String, String, &mut App)>;

type RecentAppsResult = Arc<Mutex<Option<Result<Vec<PhoneApp>, String>>>>;

/// Whether `package` is a syntactically valid Android application id, using
/// the same rule as the macOS picker (`a.b.c` with Java identifier segments).
#[must_use]
pub fn valid_android_package(package: &str) -> bool {
    let mut segments = package.split('.');
    let Some(first) = segments.next() else {
        return false;
    };
    if !valid_package_segment(first) || segments.clone().next().is_none() {
        return false;
    }
    segments.all(valid_package_segment)
}

fn valid_package_segment(segment: &str) -> bool {
    let mut chars = segment.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// The standalone picker window.
pub struct AppPickerView {
    options: MirrorOptions,
    peer_name: String,
    result: RecentAppsResult,
    loading: bool,
    package_input: Entity<TextInput>,
    package_error: bool,
    on_open: OpenAppCallback,
    list_scroll: ScrollHandle,
}

impl AppPickerView {
    /// Builds the picker and starts reading the phone's recent applications.
    pub fn new(
        options: MirrorOptions,
        peer_name: String,
        on_open: OpenAppCallback,
        cx: &mut Context<Self>,
    ) -> Self {
        let package_input =
            cx.new(|cx| TextInput::new("picker-package-input", "", "其他应用的 Android 包名", cx));
        let mut view = Self {
            options,
            peer_name,
            result: Arc::default(),
            loading: false,
            package_input,
            package_error: false,
            on_open,
            list_scroll: ScrollHandle::default(),
        };
        cx.subscribe(
            &view.package_input,
            |this, _, event: &TextInputEvent, cx| match event {
                TextInputEvent::Changed(text) => {
                    if this.package_error && valid_android_package(text.trim()) {
                        this.package_error = false;
                    }
                    cx.notify();
                }
                TextInputEvent::Submitted(text) => {
                    this.open_manual(text, cx);
                }
            },
        )
        .detach();
        view.load_recent(cx);
        view
    }

    fn load_recent(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        if let Ok(mut slot) = self.result.lock() {
            *slot = None;
        }
        let slot = Arc::clone(&self.result);
        let options = self.options.clone();
        std::thread::Builder::new()
            .name("mcl-query-recent".to_owned())
            .spawn(move || {
                let result = query_recent(&options).map_err(|error| error.to_string());
                if let Ok(mut guard) = slot.lock() {
                    *guard = Some(result);
                }
            })
            .ok();
        let watched = Arc::clone(&self.result);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let ready = watched.lock().ok().is_some_and(|guard| guard.is_some());
                if !ready {
                    continue;
                }
                let _ = this.update(cx, |view, cx| {
                    view.loading = false;
                    cx.notify();
                });
                break;
            }
        })
        .detach();
        cx.notify();
    }

    fn choose(&self, package: String, label: String, cx: &mut App) {
        if !valid_android_package(&package) {
            return;
        }
        (self.on_open)(package, label, cx);
    }

    fn open_manual(&mut self, raw: &str, cx: &mut Context<Self>) {
        let package = raw.trim().to_owned();
        if valid_android_package(&package) {
            self.package_error = false;
            self.choose(package.clone(), package, cx);
        } else {
            self.package_error = true;
        }
        cx.notify();
    }

    fn load_error(&self) -> Option<String> {
        match self.result.lock().ok()?.as_ref()? {
            Ok(_) => None,
            Err(error) => Some(error.clone()),
        }
    }

    fn apps(&self) -> Vec<PhoneApp> {
        match self.result.lock().ok().and_then(|guard| guard.clone()) {
            Some(Ok(apps)) => apps,
            _ => Vec::new(),
        }
    }
}

impl Render for AppPickerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui::palette(window.appearance());
        let apps = self.apps();
        let failed = self.load_error();

        let mut body: gpui::AnyElement = if self.loading {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(ui::spinner(22.0, p.accent))
                .child(
                    div()
                        .text_size(px(ui::CAPTION.size))
                        .text_color(argb(p.text_secondary))
                        .child("正在读取手机应用…"),
                )
                .into_any_element()
        } else if apps.is_empty() {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .px(px(16.))
                .text_size(px(ui::CAPTION.size))
                .text_color(argb(p.text_secondary))
                .child(if failed.is_some() {
                    "暂时无法读取最近应用，可以刷新或输入包名。"
                } else {
                    "手机没有返回最近应用。"
                })
                .into_any_element()
        } else {
            let rows: Vec<gpui::AnyElement> = apps
                .iter()
                .enumerate()
                .map(|(index, app)| {
                    let package = app.package.clone();
                    let label = if app.name.is_empty() {
                        app.package.clone()
                    } else {
                        app.name.clone()
                    };
                    let title = label.clone();
                    let pkg = app.package.clone();
                    let avatar = app
                        .name
                        .chars()
                        .next()
                        .or_else(|| app.package.chars().next())
                        .map_or_else(|| "A".to_owned(), |ch| ch.to_uppercase().collect());
                    div()
                        .id(SharedString::from(format!("picker-app-{index}")))
                        .debug_selector(move || format!("picker-app-{index}"))
                        .w_full()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(ui::CARD_RADIUS))
                        .flex_shrink_0()
                        .bg(argb(p.layer))
                        .border_1()
                        .border_color(argb(p.card_stroke))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.))
                        .cursor_pointer()
                        .hover(move |style| style.bg(argb(p.attention_bg)))
                        .child(
                            div()
                                .w(px(32.))
                                .h(px(32.))
                                .rounded(px(8.))
                                .bg(argb(p.accent))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(15.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(argb(p.on_accent))
                                .child(avatar),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(ui::BODY.size))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(argb(p.text))
                                        .text_ellipsis()
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .text_size(px(ui::CAPTION.size))
                                        .text_color(argb(p.text_secondary))
                                        .text_ellipsis()
                                        .child(pkg),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(16.))
                                .text_color(argb(p.text_secondary))
                                .child("↗"),
                        )
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            this.choose(package.clone(), label.clone(), cx);
                        }))
                        .into_any_element()
                })
                .collect();
            div()
                .id("picker-app-list")
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .track_scroll(&self.list_scroll)
                .flex()
                .flex_col()
                .gap(px(7.))
                .children(rows)
                .into_any_element()
        };

        if let Some(error) = failed.as_deref()
            && !self.loading
            && !apps.is_empty()
        {
            body = div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .px(px(4.))
                        .text_size(px(ui::CAPTION.size))
                        .text_color(argb(p.critical))
                        .child(format!("读取最近应用失败：{error}")),
                )
                .child(body)
                .into_any_element();
        }

        let refresh = ui::button(
            "picker-refresh",
            if self.loading {
                "读取中…"
            } else {
                "刷新"
            },
            ui::ButtonVariant::Standard,
            p,
            cx.listener(|this, _, _window, cx| this.load_recent(cx)),
        );

        div()
            .id("app-picker-root")
            .debug_selector(|| "app-picker-root".into())
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(18.))
            .bg(argb(p.bg))
            .text_color(argb(p.text))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("最近使用的应用"),
                    )
                    .child(refresh),
            )
            .child(body)
            .child(div().h(px(1.)).w_full().bg(argb(p.divider)))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(self.package_input.clone()),
                    )
                    .child(ui::button(
                        "picker-open-manual",
                        "打开",
                        ui::ButtonVariant::Accent,
                        p,
                        cx.listener(|this, _, _window, cx| {
                            let raw = this.package_input.read(cx).text().to_owned();
                            this.open_manual(&raw, cx);
                        }),
                    )),
            )
            .children(self.package_error.then(|| {
                div()
                    .text_size(px(ui::CAPTION.size))
                    .text_color(argb(p.critical))
                    .child("请输入有效的 Android 包名，例如 com.tencent.mm")
                    .into_any_element()
            }))
            .child(
                div()
                    .text_size(px(ui::CAPTION.size))
                    .text_color(argb(p.text_tertiary))
                    .child(format!("独立窗口 · {}", self.peer_name)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_validation_matches_the_macos_picker() {
        assert!(valid_android_package("com.tencent.mm"));
        assert!(valid_android_package("com.example.my_app2"));
        assert!(!valid_android_package(""));
        assert!(!valid_android_package("single"));
        assert!(!valid_android_package("com..bad"));
        assert!(!valid_android_package("com.1bad.app"));
        assert!(!valid_android_package("com.example-app"));
    }
}

#[cfg(all(test, feature = "headless-tests"))]
mod ui_tests {
    use super::*;
    use crate::app::headless_serial;
    use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
    use std::cell::RefCell;

    fn fake_options() -> MirrorOptions {
        MirrorOptions {
            identity: mc_proto::did::DidShort::from_bytes([1, 2, 3, 4]),
            name: "test-pc".to_owned(),
            peer: "127.0.0.1:9".parse().expect("loopback address"),
            identity_bundle: None,
            width: 1080,
            height: 2400,
            duration: None,
            trust_rsa_pub_pkcs1: None,
            touch_id_available: false,
            inbox_dir: None,
            on_file_received: None,
        }
    }

    #[test]
    fn picker_lists_recent_apps_and_opens_without_a_mirror_window() {
        let _serial = headless_serial();
        let opened: Rc<RefCell<Vec<(String, String)>>> = Rc::default();
        let opened_for_view = Rc::clone(&opened);
        let mut cx = TestAppContext::single();
        let (view, _) = cx.add_window_view(|_, cx| {
            AppPickerView::new(
                fake_options(),
                "Xiaomi 16".to_owned(),
                Rc::new(move |package, label, _app| {
                    opened_for_view.borrow_mut().push((package, label));
                }),
                cx,
            )
        });
        let handle = cx.update(|app| app.windows().into_iter().next().expect("window"));
        let mut vcx = VisualTestContext::from_window(handle, &cx);
        vcx.simulate_resize(size(px(380.), px(430.)));
        // Let the intentionally failing background query settle, then replace
        // it with a deterministic recent-apps response.
        std::thread::sleep(Duration::from_millis(100));
        vcx.update(|window, cx| {
            view.update(cx, |picker, cx| {
                *picker.result.lock().unwrap() = Some(Ok(vec![PhoneApp {
                    name: "微信".to_owned(),
                    package: "com.tencent.mm".to_owned(),
                    icon: String::new(),
                }]));
                picker.loading = false;
                cx.notify();
            });
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
        let row = vcx.debug_bounds("picker-app-0").expect("recent app row");
        vcx.simulate_mouse_move(row.center(), None, Modifiers::none());
        vcx.simulate_click(row.center(), Modifiers::none());
        assert_eq!(
            opened.borrow().as_slice(),
            [("com.tencent.mm".to_owned(), "微信".to_owned())]
        );

        // The manual package field accepts real clicked keyboard input and
        // validates before invoking the same open callback.
        let input = vcx
            .debug_bounds("picker-package-input")
            .expect("package input");
        vcx.simulate_mouse_move(input.center(), None, Modifiers::none());
        vcx.simulate_click(input.center(), Modifiers::none());
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        vcx.simulate_keystrokes("c o m . t e n c e n t . m m");
        vcx.update(|window, cx| {
            view.update(cx, |_picker, cx| {
                cx.notify();
            });
            let _ = window.draw(cx);
        });
        vcx.run_until_parked();
        let text = vcx.read(|app| view.read(app).package_input.read(app).text().to_owned());
        assert_eq!(text, "com.tencent.mm");
        let open = vcx
            .debug_bounds("picker-open-manual")
            .expect("manual open button");
        vcx.simulate_mouse_move(open.center(), None, Modifiers::none());
        vcx.simulate_click(open.center(), Modifiers::none());
        assert_eq!(
            opened
                .borrow()
                .last()
                .map(|(package, label)| (package.as_str(), label.as_str())),
            Some(("com.tencent.mm", "com.tencent.mm"))
        );
    }
}
