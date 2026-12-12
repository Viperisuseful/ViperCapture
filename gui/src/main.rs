//! ViperCapture desktop capture client.
//!
//! A GPU-accelerated capture studio built on gpui with gpui-kit's shadcn-style
//! components. The app is a client of the ViperCapture HTTP service: it checks
//! service health, starts the local server when needed, renders captures, and
//! keeps a browsable history with previews.

extern crate gpui_kit as gpui;

use gpui::assets::Assets;
use gpui::component::button::*;
use gpui::component::input::{Input, InputState};
use gpui::component::label::Label;
use gpui::component::spinner::Spinner;
use gpui::component::switch::Switch;
use gpui::component::*;
use gpui::prelude::*;
use gpui::*;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

mod capture;
mod history;
mod server;

use capture::{CaptureOutcome, CaptureSpec};
use history::CaptureRecord;

const FORMATS: &[&str] = &[
    "png", "jpeg", "webp", "avif", "pdf", "html", "markdown", "metadata",
];
const VIEWPORTS: &[(&str, u32, u32)] = &[
    ("HD", 1280, 720),
    ("Full HD", 1920, 1080),
    ("Phone", 390, 844),
    ("Tablet", 768, 1024),
    ("2K", 2560, 1440),
    ("4K", 3840, 2160),
];

pub struct CaptureStudio {
    url_input: Entity<InputState>,
    format: String,
    viewport_index: usize,
    full_page: bool,
    delay_ms: u32,
    phase: Phase,
    history: Vec<CaptureRecord>,
    server_online: Option<bool>,
    captures_dir: PathBuf,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone)]
enum Phase {
    Idle,
    Rendering,
    Done(CaptureOutcome),
    Failed(String),
}

impl CaptureStudio {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url_input = cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com"));
        let captures_dir = history::captures_dir();
        let history = history::load(&captures_dir);
        let _subscriptions = vec![cx.subscribe_in(
            &url_input,
            window,
            |_this, _, ev: &gpui::component::input::InputEvent, _window, cx| {
                if matches!(ev, gpui::component::input::InputEvent::PressEnter { .. }) {
                    cx.notify();
                }
            },
        )];
        let mut studio = Self {
            url_input,
            format: "png".to_string(),
            viewport_index: 1,
            full_page: true,
            delay_ms: 0,
            phase: Phase::Idle,
            history,
            server_online: None,
            captures_dir,
            _subscriptions,
        };
        studio.probe_server(cx);
        studio
    }

    fn probe_server(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let online = cx
                .background_executor()
                .spawn(async { server::health() })
                .await;
            let _ = this.update(cx, |studio, cx| {
                studio.server_online = Some(online);
                if !online {
                    studio.server_online = Some(server::spawn_local());
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_capture(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Rendering) {
            return;
        }
        let url = self.url_input.read(cx).value().to_string();
        if url.trim().is_empty() {
            self.phase = Phase::Failed("Enter a URL to capture.".into());
            cx.notify();
            return;
        }
        let (_, width, height) = VIEWPORTS[self.viewport_index];
        let spec = CaptureSpec {
            url: url.trim().to_string(),
            format: self.format.clone(),
            width,
            height,
            full_page: self.full_page,
            delay_ms: self.delay_ms,
        };
        self.phase = Phase::Rendering;
        cx.notify();
        let dir = self.captures_dir.clone();
        cx.spawn(async move |this, cx| {
            let spec_clone = spec.clone();
            let result = cx
                .background_executor()
                .spawn(async move { capture::render(&spec_clone, &dir) })
                .await;
            let _ = this.update(cx, |studio, cx| {
                match result {
                    Ok(outcome) => {
                        studio
                            .history
                            .insert(0, CaptureRecord::from_outcome(&outcome));
                        studio.history.truncate(60);
                        history::persist(&studio.captures_dir, &studio.history);
                        studio.phase = Phase::Done(outcome);
                    }
                    Err(error) => studio.phase = Phase::Failed(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn form_row(
        &mut self,
        label: &str,
        control: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let _ = cx;
        h_flex()
            .gap_3()
            .items_center()
            .child(
                div().w(px(84.)).flex_shrink_0().child(
                    Label::new(label.to_string())
                        .text_sm()
                        .text_color(cx.theme().muted_foreground),
                ),
            )
            .child(control)
    }

    fn chip(
        &self,
        id: &'static str,
        label: String,
        active: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &gpui::ClickEvent, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let theme = cx.theme();
        div()
            .id(id)
            .px_3()
            .py_1()
            .rounded_md()
            .text_sm()
            .cursor_pointer()
            .when(active, |d| {
                d.bg(theme.primary).text_color(theme.primary_foreground)
            })
            .when(!active, |d| {
                d.bg(theme.secondary).text_color(theme.secondary_foreground)
            })
            .child(label)
            .on_click(cx.listener(on_click))
    }
}

impl Render for CaptureStudio {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let rendering = matches!(self.phase, Phase::Rendering);

        let format_chips = h_flex()
            .gap_1p5()
            .flex_wrap()
            .children(FORMATS.iter().map(|f| {
                let active = self.format == *f;
                let f = f.to_string();
                self.chip(
                    Box::leak(format!("fmt-{f}").into_boxed_str()),
                    f.clone(),
                    active,
                    cx,
                    move |this, _, _, cx| {
                        this.format = f.clone();
                        cx.notify();
                    },
                )
                .into_any_element()
            }));

        let viewport_chips =
            h_flex()
                .gap_1p5()
                .flex_wrap()
                .children(
                    VIEWPORTS
                        .iter()
                        .enumerate()
                        .map(|(index, (label, width, height))| {
                            let active = self.viewport_index == index;
                            let text = format!("{label} {width}×{height}");
                            self.chip(
                                Box::leak(format!("vp-{index}").into_boxed_str()),
                                text,
                                active,
                                cx,
                                move |this, _, _, cx| {
                                    this.viewport_index = index;
                                    cx.notify();
                                },
                            )
                            .into_any_element()
                        }),
                );

        let status_text = match self.server_online {
            Some(true) => "server online",
            Some(false) => "starting server…",
            None => "checking server…",
        };

        let preview: AnyElement = match &self.phase {
            Phase::Idle => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(Label::new("Enter a URL and capture").text_color(theme.muted_foreground))
                .into_any_element(),
            Phase::Rendering => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .child(Spinner::new())
                .child(Label::new("Rendering…").text_color(theme.muted_foreground))
                .into_any_element(),
            Phase::Failed(error) => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(Label::new(error.clone()).text_color(theme.danger))
                .into_any_element(),
            Phase::Done(outcome) => {
                let meta = format!(
                    "{} · {:.0} ms · {} bytes",
                    outcome.media_type, outcome.elapsed_ms, outcome.bytes
                );
                let mut column = v_flex().size_full().gap_2();
                if outcome.media_type.starts_with("image/") {
                    column = column.child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .rounded_lg()
                            .child(
                                img(ImageSource::Resource(Resource::Path(std::sync::Arc::from(
                                    outcome.file.as_path(),
                                ))))
                                .object_fit(ObjectFit::Contain)
                                .size_full(),
                            ),
                    );
                } else {
                    column = column.child(
                        div().flex_1().child(
                            Label::new(format!("Document saved to {}", outcome.file.display()))
                                .text_color(theme.muted_foreground),
                        ),
                    );
                }
                column
                    .child(
                        Label::new(meta)
                            .text_xs()
                            .text_color(theme.muted_foreground),
                    )
                    .into_any_element()
            }
        };

        let history_strip =
            h_flex()
                .gap_2()
                .overflow_x_hidden()
                .children(self.history.iter().take(8).map(|record| {
                    div()
                        .id(ElementId::Name(format!("hist-{}", record.id).into()))
                        .w(px(112.))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .v_flex()
                        .gap_1()
                        .child(
                            div()
                                .h(px(64.))
                                .w_full()
                                .rounded_md()
                                .overflow_hidden()
                                .bg(theme.secondary)
                                .when(record.is_image, |d| {
                                    d.child(
                                        img(ImageSource::Resource(Resource::Path(
                                            std::sync::Arc::from(record.file.as_path()),
                                        )))
                                        .object_fit(ObjectFit::Cover)
                                        .size_full(),
                                    )
                                }),
                        )
                        .child(
                            Label::new(record.label.clone())
                                .text_xs()
                                .text_color(theme.muted_foreground),
                        )
                        .on_click(cx.listener(|_this, _, _, _cx| {}))
                }));

        let form = v_flex()
            .gap_4()
            .p_5()
            .w(px(420.))
            .flex_shrink_0()
            .h_full()
            .border_r_1()
            .border_color(theme.border)
            .child(Label::new("Capture").text_xl())
            .child(Input::new(&self.url_input).cleanable(true))
            .child(self.form_row("Format", format_chips, cx))
            .child(self.form_row("Viewport", viewport_chips, cx))
            .child(
                Switch::new("full-page")
                    .checked(self.full_page)
                    .label("Full page")
                    .on_click(cx.listener(|this, checked, _, cx| {
                        this.full_page = *checked;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("capture")
                    .primary()
                    .label(if rendering { "Rendering…" } else { "Capture" })
                    .icon(IconName::Check)
                    .when(rendering, |b| b.disabled(true))
                    .on_click(cx.listener(|this, _, _, cx| this.start_capture(cx))),
            );

        let main = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .p_5()
            .gap_4()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .p_3()
                    .child(preview),
            )
            .child(
                Label::new("Recent captures")
                    .text_sm()
                    .text_color(theme.muted_foreground),
            )
            .child(history_strip);

        div()
            .size_full()
            .v_flex()
            .bg(theme.background)
            .child(
                h_flex()
                    .w_full()
                    .px_5()
                    .py_3()
                    .border_b_1()
                    .border_color(theme.border)
                    .justify_between()
                    .items_center()
                    .child(Label::new("ViperCapture Studio").text_lg())
                    .child(
                        Label::new(status_text)
                            .text_xs()
                            .text_color(theme.muted_foreground),
                    ),
            )
            .child(h_flex().flex_1().min_h_0().child(form).child(main))
    }
}

fn main() {
    let app = gpui::application().with_assets(Assets);
    app.run(move |cx| {
        gpui::init(cx);
        let window_options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(1120.), px(760.)), cx)),
            titlebar: Some(TitlebarOptions {
                title: Some("ViperCapture Studio".into()),
                ..Default::default()
            }),
            app_id: Some("vipercapture".to_string()),
            ..Default::default()
        };
        gpui::open_window(window_options, cx, |window, cx| {
            cx.new(|cx| CaptureStudio::new(window, cx))
        })
        .detach_and_log_err(cx);
    });
}
