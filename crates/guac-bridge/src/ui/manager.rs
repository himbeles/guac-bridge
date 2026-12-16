use crate::{
    controls::{Colors, Icon, Kind, button, caption, column, dot, heading, icon, row},
    field::{Field, Input},
    form::{Form, FormEvent},
};
use anyhow::Result;
use gpui::{
    ClipboardItem, Context, Div, Entity, FocusHandle, KeyDownEvent, PathBuilder, RenderImage, Role,
    Window, canvas, div, img, point, prelude::*, px, relative, rgba,
};
use guac_bridge::desktop::{self, Bridge, Snapshot, bytes, rates};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

const POLL: Duration = Duration::from_secs(2);
const SAMPLES: usize = 30;

#[derive(Default)]
struct Activity {
    previous: Option<Snapshot>,
    samples: VecDeque<(f64, f64)>,
}
impl Activity {
    fn record(&mut self, current: &Snapshot) {
        if let Some(old) = &self.previous {
            if current.uptime_ms <= old.uptime_ms {
                return;
            }
            if self.samples.len() == SAMPLES {
                self.samples.pop_front();
            }
            self.samples.push_back(rates(old, current));
        }
        self.previous = Some(current.clone());
    }
}

struct Confirmation {
    // The full authenticated handles are kept until confirmation, never just
    // a port, a list index or a query to re-evaluate later.
    targets: Vec<Bridge>,
    all: bool,
    unavailable: usize,
}

impl Confirmation {
    fn new(bridges: &[Bridge], selected: Option<&str>) -> Option<Self> {
        let targets: Vec<_> = bridges
            .iter()
            .filter(|b| b.online && selected.is_none_or(|id| id == b.instance))
            .cloned()
            .collect();
        (!targets.is_empty()).then(|| Self {
            targets,
            all: selected.is_none(),
            unavailable: bridges.iter().filter(|b| !b.online).count(),
        })
    }
}

pub struct Manager {
    logo: Arc<RenderImage>,
    focus: FocusHandle,
    cancel: FocusHandle,
    confirm: FocusHandle,
    filter: Input,
    bridges: Vec<Bridge>,
    history: HashMap<String, Activity>,
    selected: Option<String>,
    loading: bool,
    confirm_when_ready: bool,
    pending: Option<Confirmation>,
    stopping: bool,
    form: Option<Entity<Form>>,
    error: Option<String>,
    notice: Option<String>,
}

impl Manager {
    pub fn new(
        logo: Arc<RenderImage>,
        confirm_all: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let filter = Field::search(cx);
        cx.observe(&filter, |_, _, cx| cx.notify()).detach();
        cx.spawn(async move |this, cx| {
            loop {
                let result = cx.background_spawn(async { desktop::bridges() }).await;
                if this
                    .update(cx, |view, cx| {
                        view.refresh(result);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                cx.background_executor().timer(POLL).await;
            }
        })
        .detach();
        Self {
            logo,
            focus,
            cancel: cx.focus_handle(),
            confirm: cx.focus_handle(),
            filter,
            bridges: vec![],
            history: HashMap::new(),
            selected: None,
            loading: true,
            confirm_when_ready: confirm_all,
            pending: None,
            stopping: false,
            form: None,
            error: None,
            notice: None,
        }
    }

    fn refresh(&mut self, result: Result<Vec<Bridge>>) {
        self.loading = false;
        match result {
            Err(error) => {
                self.error = Some(format!("Cannot read bridges. {error:#}"));
                self.confirm_when_ready = false;
            }
            Ok(bridges) => {
                self.history
                    .retain(|id, _| bridges.iter().any(|b| &b.instance == id && b.online));
                for b in &bridges {
                    if let Some(usage) = &b.usage {
                        self.history
                            .entry(b.instance.clone())
                            .or_default()
                            .record(usage);
                    }
                }
                self.bridges = bridges;
                if std::mem::take(&mut self.confirm_when_ready) {
                    self.pending = Confirmation::new(&self.bridges, None);
                }
            }
        }
    }

    pub fn ask_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stopping || self.pending.is_some() {
            return;
        }
        if self.loading {
            self.confirm_when_ready = true;
            return;
        }
        self.pending = Confirmation::new(&self.bridges, None);
        if self.pending.is_some() {
            window.focus(&self.focus, cx);
        } else {
            self.info("No running bridges to stop.", cx);
        }
        cx.notify();
    }

    fn stop_confirmed(&mut self, cx: &mut Context<Self>) {
        let Some(confirm) = self.pending.take() else {
            return;
        };
        self.stopping = true;
        self.error = None;
        self.notice = None;
        let count = confirm.targets.len();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { desktop::stop_bridges(&confirm.targets) })
                .await;
            let latest = cx.background_spawn(async { desktop::bridges() }).await;
            let _ = this.update(cx, |view, cx| {
                view.stopping = false;
                view.refresh(latest);
                match result {
                    Ok(()) => view.info(
                        &format!(
                            "Stop requested for {count} {}.",
                            plural(count, "bridge", "bridges")
                        ),
                        cx,
                    ),
                    Err(error) => view.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn info(&mut self, message: &str, cx: &mut Context<Self>) {
        self.notice = Some(message.into());
        let shown = self.notice.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            let _ = this.update(cx, |view, cx| {
                if view.notice == shown {
                    view.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn new_bridge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = cx.new(|cx| Form::new(window, cx));
        cx.subscribe_in(&form, window, |view, _, event, window, cx| {
            view.form = None;
            window.focus(&view.focus, cx);
            if matches!(event, FormEvent::Started) {
                view.filter
                    .update(cx, |field, cx| field.set("", window, cx));
                view.info("Bridge ready.", cx);
            }
            cx.notify();
        })
        .detach();
        self.form = Some(form);
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        match key.key.as_str() {
            "tab" if self.pending.is_some() => {
                // Both directions cycle between the two dialog buttons.
                let confirm = self.cancel.is_focused(window)
                    || (!self.confirm.is_focused(window) && key.modifiers.shift);
                window.focus(if confirm { &self.confirm } else { &self.cancel }, cx);
            }
            "tab" => {
                if key.modifiers.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
            }
            "escape" if self.pending.is_some() => {
                self.pending = None;
                window.focus(&self.focus, cx);
            }
            "escape" if self.form.is_none() => {
                self.filter
                    .update(cx, |field, cx| field.set("", window, cx));
                window.focus(&self.focus, cx);
            }
            "f" if (key.modifiers.control || key.modifiers.platform)
                && self.pending.is_none()
                && self.form.is_none() =>
            {
                window.focus(&self.filter.read(cx).focus.clone(), cx)
            }
            "w" if key.modifiers.platform || key.modifiers.control => window.remove_window(),
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    fn open(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { open_document(path) })
                .await;
            if let Err(e) = result {
                let _ = this.update(cx, |view, cx| {
                    view.error = Some(format!("Cannot open document. {e:#}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn toolbar(&self, c: Colors, cx: &mut Context<Self>) -> Div {
        let running = self.bridges.iter().filter(|b| b.online).count();
        let count = if self.loading {
            "Checking…".into()
        } else {
            format!("{running} running")
        };
        row()
            .flex_none()
            .h(px(76.))
            .px(px(24.))
            .gap(px(12.))
            .border_b_1()
            .border_color(c.line)
            .child(img(self.logo.clone()).size(px(34.)))
            .child(heading("Bridges", 23.))
            .child(
                row()
                    .gap(px(7.))
                    .px(px(10.))
                    .py(px(4.))
                    .rounded_full()
                    .text_size(px(13.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(if running > 0 { c.accent } else { c.muted })
                    .bg(if running > 0 { c.selected } else { c.hover })
                    .child(dot(if running > 0 { c.live } else { c.muted }))
                    .child(gpui::text!(count)),
            )
            .child(div().flex_1())
            .child(button(
                "stop-all",
                if self.stopping {
                    "Stopping…"
                } else {
                    "Stop All"
                },
                Kind::Danger,
                Some(Icon::Stop),
                running > 0 && !self.stopping,
                c,
                cx.listener(|view, _, window, cx| view.ask_all(window, cx)),
            ))
            .child(button(
                "new",
                "New bridge",
                Kind::Primary,
                Some(Icon::Add),
                !self.stopping,
                c,
                cx.listener(|view, _, window, cx| view.new_bridge(window, cx)),
            ))
    }

    fn sidebar(
        &self,
        visible: &[&Bridge],
        selected: Option<&Bridge>,
        c: Colors,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut list = column()
            .id("bridges")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        for bridge in visible {
            let active = selected.is_some_and(|b| b.instance == bridge.instance);
            let id = bridge.instance.clone();
            let route = short_route(bridge);
            let status = if bridge.online { c.live } else { c.danger };
            let sub = if !bridge.online {
                "Unresponsive".to_owned()
            } else {
                bridge
                    .destination()
                    .split("://")
                    .nth(1)
                    .unwrap_or_default()
                    .split('/')
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            };
            let entry = column()
                .id(id.clone())
                .role(Role::Button)
                .tab_stop(true)
                .focusable()
                .aria_label(format!(
                    "{} {} {}",
                    bridge.bridge_type(),
                    bridge.gateway(),
                    route
                ))
                .aria_selected(active)
                .flex_none()
                .cursor_pointer()
                .border_b_1()
                .border_color(c.line)
                .bg(if active { c.selected } else { c.sidebar })
                .when(!active, |e| e.hover(move |s| s.bg(c.hover)))
                .focus_visible(move |s| s.border_color(c.down))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.selected = Some(id.clone());
                    cx.notify();
                }))
                .child(
                    column()
                        .border_l(px(3.))
                        .border_color(if active { c.live } else { c.sidebar })
                        .px(px(20.))
                        .py(px(16.))
                        .gap(px(6.))
                        .child(
                            row()
                                .gap(px(10.))
                                .child(dot(status))
                                .child(heading(bridge.bridge_type(), 16.))
                                .child(div().flex_1())
                                .child(
                                    div()
                                        .rounded(px(5.))
                                        .px(px(7.))
                                        .py(px(2.))
                                        .bg(if active { c.surface } else { c.hover })
                                        .text_size(px(12.))
                                        .text_color(c.muted)
                                        .child(bridge.gateway().to_owned()),
                                ),
                        )
                        .child(div().truncate().text_size(px(14.)).child(route))
                        .child(caption(sub, c).truncate()),
                );
            list = list.child(entry);
        }
        if visible.is_empty() {
            list = list.child(
                caption(
                    if self.loading {
                        "Checking for bridges…"
                    } else if self.bridges.is_empty() {
                        "No registered bridges"
                    } else {
                        "No matches"
                    },
                    c,
                )
                .px(px(22.))
                .py(px(18.)),
            );
        }
        column()
            .w(relative(0.37))
            .max_w(px(390.))
            .min_w(px(290.))
            .h_full()
            .bg(c.sidebar)
            .border_r_1()
            .border_color(c.line)
            .child(
                div()
                    .flex_none()
                    .p(px(18.))
                    .border_b_1()
                    .border_color(c.line)
                    .child(self.filter.clone()),
            )
            .child(list)
            .child(
                row()
                    .flex_none()
                    .justify_between()
                    .px(px(10.))
                    .h(px(52.))
                    .border_t_1()
                    .border_color(c.line)
                    .child(button(
                        "licenses",
                        "Licenses",
                        Kind::Quiet,
                        Some(Icon::File),
                        true,
                        c,
                        cx.listener(|view, _, _, cx| view.open(None, cx)),
                    ))
                    .child(caption(concat!("v", env!("CARGO_PKG_VERSION")), c).pr(px(10.))),
            )
    }

    fn details(&self, b: &Bridge, c: Colors, cx: &mut Context<Self>) -> Div {
        let reverse = b.reverse();
        let endpoint = b.listener();
        let id = b.instance.clone();
        let log = b.log_path().cloned();
        let status = if b.online { c.live } else { c.danger };
        let mut body = column()
            .gap(px(20.))
            .p(px(26.))
            .child(
                row()
                    .justify_between()
                    .gap(px(10.))
                    .child(heading(b.bridge_type(), 23.))
                    .child(
                        row()
                            .gap(px(7.))
                            .text_color(status)
                            .text_size(px(14.))
                            .child(dot(status))
                            .child(if b.online { "Running" } else { "Unresponsive" }),
                    ),
            )
            .child(
                column()
                    .gap(px(12.))
                    .child(
                        row()
                            .gap(px(8.))
                            .child(
                                property(
                                    if reverse {
                                        "Listening on server"
                                    } else {
                                        "Listening locally"
                                    },
                                    b.listener(),
                                    c,
                                )
                                .flex_1(),
                            )
                            .child(button(
                                "copy",
                                "Copy",
                                Kind::Quiet,
                                Some(Icon::Copy),
                                true,
                                c,
                                cx.listener(move |view, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        endpoint.clone(),
                                    ));
                                    view.info("Listening endpoint copied.", cx);
                                }),
                            )),
                    )
                    .child(property(
                        if reverse {
                            "Forwarding locally"
                        } else {
                            "Forwarding to server"
                        },
                        b.service(),
                        c,
                    )),
            )
            .child(rule(c))
            .child(
                column()
                    .gap(px(10.))
                    .child(property("Gateway", b.gateway().into(), c))
                    .child(property("Gateway URL", b.destination(), c))
                    .child(property("Gateway user", b.user().into(), c))
                    .when_some(b.server(), |d, server| {
                        d.child(property("SSH server", server, c))
                    }),
            )
            .child(rule(c));
        if let Some(stats) = &b.usage {
            let history = self.history.get(&b.instance);
            let samples = history.map(|a| a.samples.clone()).unwrap_or_default();
            let rates = samples.back().copied();
            let peak = samples
                .iter()
                .map(|(up, down)| up.max(*down))
                .fold(0_f64, f64::max);
            let connections = stats.connections;
            let count = format!(
                "{connections} {} · {} total",
                if connections == 1 {
                    "connection"
                } else {
                    "connections"
                },
                stats.total_connections
            );
            let elapsed = stats.uptime_ms / 1000;
            let idle = match stats.idle_ms {
                None => "Waiting for traffic".to_string(),
                Some(ms) if ms < 3000 => "Transferring".to_string(),
                Some(ms) => format!("Idle for {}", duration(ms / 1000)),
            };
            body = body.child(
                column()
                    .gap(px(13.))
                    .child(
                        row()
                            .justify_between()
                            .child(heading("Activity", 17.))
                            .child(caption(count, c)),
                    )
                    .child(chart(samples, peak.max(1.), c))
                    .child(
                        row()
                            .gap(px(18.))
                            .child(metric(
                                "Upload",
                                rates.map(|r| r.0),
                                stats.uploaded,
                                c,
                                Icon::Up,
                                c.live,
                            ))
                            .child(metric(
                                "Download",
                                rates.map(|r| r.1),
                                stats.downloaded,
                                c,
                                Icon::Down,
                                c.down,
                            )),
                    )
                    .child(
                        row()
                            .justify_between()
                            .gap(px(8.))
                            .child(caption(
                                format!("{}   ·   Uptime {}", idle, duration(elapsed)),
                                c,
                            ))
                            .when(peak > 0., |r| {
                                r.child(caption(format!("Peak {}/s", bytes(peak)), c))
                            }),
                    ),
            );
        } else {
            body = body.child(caption("The control socket did not respond. This registration will be kept and skipped by Stop All.", c));
        }
        column()
            .flex_1()
            .h_full()
            .child(
                div()
                    .id("detail")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(
                row()
                    .flex_none()
                    .h(px(72.))
                    .justify_between()
                    .px(px(24.))
                    .border_t_1()
                    .border_color(c.line)
                    .child(button(
                        "log",
                        "Open log",
                        Kind::Normal,
                        Some(Icon::Log),
                        log.is_some(),
                        c,
                        cx.listener(move |view, _, _, cx| view.open(log.clone(), cx)),
                    ))
                    .child(button(
                        "stop-one",
                        "Stop bridge",
                        Kind::Danger,
                        Some(Icon::Stop),
                        b.online && !self.stopping,
                        c,
                        cx.listener(move |view, _, window, cx| {
                            view.pending = Confirmation::new(&view.bridges, Some(&id));
                            window.focus(&view.focus, cx);
                            cx.notify();
                        }),
                    )),
            )
    }

    fn confirm(&self, pending: &Confirmation, c: Colors, cx: &mut Context<Self>) -> Div {
        let count = pending.targets.len();
        let connections = pending
            .targets
            .iter()
            .filter_map(|b| b.usage.as_ref())
            .fold(0u64, |sum, s| sum.saturating_add(s.connections));
        let title = if pending.all {
            if count == 1 {
                "Stop the only running bridge?".into()
            } else {
                format!("Stop all {count} bridges?")
            }
        } else {
            format!("Stop {}?", pending.targets[0].bridge_type())
        };
        let warning = match connections {
            0 => "Any active connections will disconnect.".to_owned(),
            1 => "This will disconnect 1 active connection.".to_owned(),
            n => format!("This will disconnect {n} active connections."),
        };
        let mut list = column()
            .id("confirmed-bridges")
            .max_h(px(185.))
            .overflow_y_scroll();
        for b in &pending.targets {
            list = list.child(
                row()
                    .flex_none()
                    .py(px(9.))
                    .gap(px(12.))
                    .border_b_1()
                    .border_color(c.line)
                    .child(heading(b.bridge_type(), 14.))
                    .child(div().flex_1())
                    .child(caption(short_route(b), c).truncate()),
            );
        }
        let dialog = column()
            .id("stop-dialog")
            .role(Role::AlertDialog)
            .aria_label(title.clone())
            .w(px(480.))
            .p(px(24.))
            .rounded(px(14.))
            .shadow_xl()
            .bg(c.surface)
            .gap(px(16.))
            .child(heading(title, 21.))
            .child(gpui::text!(warning))
            .child(list)
            .when(pending.all && pending.unavailable > 0, |d| {
                d.child(caption(
                    format!(
                        "Skipping {} unresponsive {}.",
                        pending.unavailable,
                        plural(pending.unavailable, "registration", "registrations")
                    ),
                    c,
                ))
            })
            .child(
                row()
                    .justify_end()
                    .gap(px(10.))
                    .child(
                        button(
                            "cancel-stop",
                            "Cancel",
                            Kind::Normal,
                            None,
                            true,
                            c,
                            cx.listener(|view, _, window, cx| {
                                view.pending = None;
                                window.focus(&view.focus, cx);
                                cx.notify();
                            }),
                        )
                        .track_focus(&self.cancel),
                    )
                    .child(
                        button(
                            "confirm-stop",
                            "Disconnect and stop",
                            Kind::Confirm,
                            None,
                            true,
                            c,
                            cx.listener(|view, _, window, cx| {
                                window.focus(&view.focus, cx);
                                view.stop_confirmed(cx);
                            }),
                        )
                        .track_focus(&self.confirm),
                    ),
            );
        row()
            .absolute()
            .inset_0()
            .bg(rgba(0x0b201a65))
            .justify_center()
            .occlude()
            .child(dialog)
    }
}

impl Render for Manager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::from(window);
        let query = self.filter.read(cx).text.trim().to_lowercase();
        let visible: Vec<_> = self
            .bridges
            .iter()
            .filter(|b| {
                query.is_empty()
                    || format!(
                        "{} {} {} {} {}",
                        b.label,
                        b.gateway(),
                        b.destination(),
                        b.user(),
                        b.server().unwrap_or_default()
                    )
                    .to_lowercase()
                    .contains(&query)
            })
            .collect();
        let selected = visible
            .iter()
            .copied()
            .find(|b| Some(&b.instance) == self.selected.as_ref())
            .or_else(|| visible.first().copied());
        let mut root = column()
            .relative()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .bg(c.surface)
            .text_color(c.text)
            .text_size(px(14.))
            .line_height(relative(1.35));
        if let Some(form) = &self.form {
            root = root.child(form.clone());
        } else {
            let right = if let Some(b) = selected {
                self.details(b, c, cx)
            } else {
                column()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .child(img(self.logo.clone()).size(px(54.)))
                    .child(heading(
                        if self.loading {
                            "Checking bridges…"
                        } else if self.bridges.is_empty() {
                            "No bridges running"
                        } else {
                            "No bridges match"
                        },
                        20.,
                    ))
                    .child(caption(
                        if self.bridges.is_empty() {
                            "Use New bridge or start one from the CLI."
                        } else {
                            "Try a different filter."
                        },
                        c,
                    ))
            };
            root = root.child(self.toolbar(c, cx)).child(
                row()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .child(self.sidebar(&visible, selected, c, cx))
                    .child(right),
            );
            if let Some(message) = self.error.as_ref().or(self.notice.as_ref()) {
                let error = self.error.is_some();
                root = root.child(
                    row()
                        .flex_none()
                        .px(px(20.))
                        .py(px(6.))
                        .gap(px(10.))
                        .bg(if error { c.danger_bg } else { c.selected })
                        .child(
                            div()
                                .id("status")
                                .flex_1()
                                .max_h(px(90.))
                                .overflow_y_scroll()
                                .child(gpui::text!(message.clone())),
                        )
                        .child(button(
                            "dismiss",
                            "Dismiss",
                            Kind::Quiet,
                            Some(Icon::Close),
                            true,
                            c,
                            cx.listener(|view, _, _, cx| {
                                view.error = None;
                                view.notice = None;
                                cx.notify();
                            }),
                        )),
                );
            }
        }
        if let Some(pending) = &self.pending {
            root = root.child(self.confirm(pending, c, cx));
        }
        root
    }
}

fn plural(n: usize, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 { one } else { many }
}
fn duration(seconds: u64) -> String {
    if seconds >= 3600 {
        format!("{}h {}m", seconds / 3600, seconds / 60 % 60)
    } else if seconds >= 60 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}
fn short_route(bridge: &Bridge) -> String {
    let (a, b) = if bridge.reverse() {
        ("Server", "Local")
    } else {
        ("Local", "Server")
    };
    let short = |value: String| {
        value
            .strip_prefix("127.0.0.1:")
            .unwrap_or(&value)
            .to_owned()
    };
    format!(
        "{a} {}  →  {b} {}",
        short(bridge.listener()),
        short(bridge.service())
    )
}
fn rule(c: Colors) -> Div {
    div().h(px(1.)).bg(c.line).w_full().flex_none()
}
fn property(label: &'static str, value: String, c: Colors) -> gpui::Stateful<Div> {
    row()
        .id(label)
        .role(Role::Group)
        .aria_label(format!("{label} {value}"))
        .gap(px(10.))
        .child(caption(label, c).w(px(154.)).flex_none())
        .child(div().flex_1().min_w_0().truncate().child(value))
}
fn metric(
    label: &'static str,
    rate: Option<f64>,
    total: u64,
    c: Colors,
    kind: Icon,
    color: gpui::Rgba,
) -> gpui::Stateful<Div> {
    let speed = rate.map_or_else(|| "—".into(), |n| format!("{}/s", bytes(n)));
    let total = bytes(total as f64);
    column()
        .id(label)
        .role(Role::Group)
        .aria_label(format!("{label} {speed}, {total} total"))
        .flex_1()
        .gap(px(4.))
        .child(
            row()
                .gap(px(6.))
                .child(icon(kind, color))
                .child(heading(speed, 16.).text_color(c.text)),
        )
        .child(caption(format!("{label}  ·  {total} total"), c))
}

fn chart(samples: VecDeque<(f64, f64)>, peak: f64, c: Colors) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            for i in [0., 0.5, 1.] {
                let y = bounds.top() + bounds.size.height * i;
                let mut line = PathBuilder::stroke(px(1.));
                line.move_to(point(bounds.left(), y));
                line.line_to(point(bounds.right(), y));
                if let Ok(path) = line.build() {
                    window.paint_path(path, c.line);
                }
            }
            for (upload, color) in [(false, c.down), (true, c.live)] {
                let mut line = PathBuilder::stroke(px(2.));
                let n = samples.len().max(2);
                for (i, (up, down)) in samples.iter().enumerate() {
                    let value = if upload { *up } else { *down };
                    let x = bounds.left() + bounds.size.width * (i as f32 / (n - 1) as f32);
                    let y = bounds.bottom()
                        - px(1.)
                        - (bounds.size.height - px(4.)) * (value / peak) as f32;
                    if i == 0 {
                        line.move_to(point(x, y));
                    } else {
                        line.line_to(point(x, y));
                    }
                }
                if samples.len() >= 2
                    && let Ok(path) = line.build()
                {
                    window.paint_path(path, color);
                }
            }
        },
    )
    .w_full()
    .h(px(95.))
    .flex_none()
}

fn open_document(path: Option<PathBuf>) -> Result<()> {
    let path = match path {
        Some(path) => path.canonicalize()?,
        None => {
            let path = desktop::data_directory()?.join("licenses.txt");
            std::fs::write(&path, guac_bridge::licensing::text())?;
            path
        }
    };
    #[cfg(windows)]
    let mut command = std::process::Command::new("notepad.exe");
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut cmd = std::process::Command::new("open");
        cmd.arg("-t");
        cmd
    };
    #[cfg(target_os = "linux")]
    let mut command = {
        anyhow::ensure!(
            matches!(
                path.extension().and_then(|v| v.to_str()),
                Some("log" | "txt")
            ),
            "Use a text editor to open {}",
            path.display()
        );
        std::process::Command::new("xdg-open")
    };
    let mut child = command.arg(path).spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_ignores_stale_snapshots_and_bounds_history() {
        let mut activity = Activity::default();
        for index in 0..=SAMPLES as u64 + 2 {
            activity.record(&Snapshot {
                uptime_ms: index * 2_000,
                uploaded: index * index * 2,
                downloaded: index * 20,
                ..Default::default()
            });
            activity.record(&Snapshot::default());
        }
        assert_eq!(activity.samples.len(), SAMPLES);
        assert_eq!(activity.samples.front(), Some(&(5., 10.)));
        assert_eq!(
            activity.samples.back(),
            Some(&(2. * SAMPLES as f64 + 3., 10.))
        );
    }
}
