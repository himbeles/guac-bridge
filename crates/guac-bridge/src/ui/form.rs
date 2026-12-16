//! Native bridge creation. Copy and Start share the CLI parser and validation.
//! Passwords are deliberately separate from the copyable command.
use crate::{
    controls::{Colors, Icon, Kind, button, caption, column, heading, icon, row},
    field::{Field, Input},
};
use anyhow::{Result, ensure};
use gpui::{
    App, ClipboardItem, Context, Div, EventEmitter, FocusHandle, KeyDownEvent, Window, div,
    prelude::*, px,
};
use guac_bridge::desktop::Launch;

const GUACAMOLE_HINT: &str = "https://gateway.example.org/guacamole/#/client/…";

pub enum FormEvent {
    Cancelled,
    Started,
}
impl EventEmitter<FormEvent> for Form {}

pub struct Form {
    focus: FocusHandle,
    mode: &'static str,
    reverse: bool,
    fortigate: bool,
    windows: bool,
    advanced: bool,
    client_host: Input,
    client_port: Input,
    remote_host: Input,
    remote_port: Input,
    gateway_url: Input,
    gateway_user: Input,
    password: Input,
    server_host: Input,
    server_port: Input,
    server_user: Input,
    server_password: Input,
    ca_file: Input,
    error: Option<String>,
    copied: bool,
    starting: bool,
}

impl Form {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let gateway_url = Field::new("Gateway URL", GUACAMOLE_HINT, "", cx);
        window.focus(&gateway_url.read(cx).focus.clone(), cx);
        Self {
            focus: cx.focus_handle(),
            mode: "tcp",
            reverse: false,
            fortigate: false,
            windows: false,
            advanced: false,
            client_host: Field::new("Client host", "Client IP", "127.0.0.1", cx),
            client_port: Field::new("Client port", "Port", "8000", cx),
            remote_host: Field::new("Server host", "Server IP", "127.0.0.1", cx),
            remote_port: Field::new("Server port", "Port", "8000", cx),
            gateway_url,
            gateway_user: Field::new("Gateway user", "Username", "", cx),
            password: Field::password("Gateway password", cx),
            server_host: Field::new("SSH server", "workstation.local", "", cx),
            server_port: Field::new("SSH port", "22", "22", cx),
            server_user: Field::new("SSH user", "Username", "", cx),
            server_password: Field::password("SSH password", cx),
            ca_file: Field::new("CA certificate", "Optional PEM file path", "", cx),
            error: None,
            copied: false,
            starting: false,
        }
    }

    fn set_mode(&mut self, mode: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.reverse = false;
        let (client, remote) = match mode {
            "ssh" => ("2222", "22"),
            "rdp" => ("33899", "3389"),
            _ => ("8000", "8000"),
        };
        self.client_port
            .update(cx, |f, cx| f.set(client, window, cx));
        self.remote_port
            .update(cx, |f, cx| f.set(remote, window, cx));
        self.error = None;
        cx.notify();
    }

    fn command(&self, cx: &App) -> Result<(Launch, String)> {
        let value = |field: &Input| field.read(cx).text.trim().to_owned();
        let url = value(&self.gateway_url);
        ensure!(
            url.starts_with("https://") || url.starts_with("http://"),
            "Enter the full gateway URL, including https:// or http://."
        );
        let mut args = vec![self.mode.into(), url];
        if self.reverse {
            args.push("--reverse".into());
        }
        for (flag, field) in [
            ("--host", &self.client_host),
            ("--port", &self.client_port),
            ("--remote-host", &self.remote_host),
            ("--remote-port", &self.remote_port),
            ("--user", &self.gateway_user),
        ] {
            args.extend([flag.into(), value(field)]);
        }
        if self.windows || self.fortigate {
            args.extend(["--server-os".into(), "windows".into()]);
        }
        if self.fortigate {
            args.extend(["--gateway".into(), "fortigate".into()]);
            for (flag, field) in [
                ("--server-host", &self.server_host),
                ("--server-port", &self.server_port),
                ("--server-user", &self.server_user),
            ] {
                args.extend([flag.into(), value(field)]);
            }
        }
        if !value(&self.ca_file).is_empty() {
            args.extend(["--ca-file".into(), value(&self.ca_file)]);
        }
        let launch = Launch::parse(&args)?;
        let command = format!(
            "guac-bridge {}",
            args.iter()
                .map(|arg| quote(arg, cfg!(windows)))
                .collect::<Vec<_>>()
                .join(" ")
        );
        Ok((launch, command))
    }

    fn submit(&mut self, copy: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        self.copied = false;
        cx.notify();
        let (launch, command) = match self.command(cx) {
            Ok(valid) => valid,
            Err(error) => {
                self.error = Some(
                    error
                        .to_string()
                        .lines()
                        .next()
                        .unwrap_or("Check the connection settings.")
                        .into(),
                );
                return;
            }
        };
        if copy {
            cx.write_to_clipboard(ClipboardItem::new_string(command));
            self.copied = true;
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                let _ = this.update(cx, |form, cx| {
                    form.copied = false;
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let mut take = |field: &Input| {
            field.update(cx, |f, cx| {
                let text = f.text.clone();
                f.set("", window, cx);
                (!text.is_empty()).then_some(text)
            })
        };
        let password = take(&self.password);
        let server_password = if self.fortigate {
            take(&self.server_password)
        } else {
            None
        };
        self.starting = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { launch.start(password, server_password) })
                .await;
            let _ = this.update(cx, |form, cx| {
                form.starting = false;
                match result {
                    Ok(()) => cx.emit(FormEvent::Started),
                    Err(error) => form.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn options(&self, c: Colors, cx: &mut Context<Self>) -> Div {
        let mut modes = row().gap(px(6.));
        for (id, label) in [("tcp", "TCP"), ("ssh", "SSH"), ("rdp", "RDP")] {
            modes = modes.child(button(
                id,
                label,
                choice(self.mode == id),
                None,
                true,
                c,
                cx.listener(move |form, _, window, cx| form.set_mode(id, window, cx)),
            ));
        }
        let mut controls = row().justify_between().gap(px(8.)).child(modes);
        if self.mode == "tcp" {
            controls = controls.child(
                row()
                    .gap(px(6.))
                    .child(button(
                        "forward",
                        "Forward",
                        choice(!self.reverse),
                        (!self.reverse).then_some(Icon::Check),
                        true,
                        c,
                        cx.listener(|form, _, _, cx| {
                            form.reverse = false;
                            cx.notify();
                        }),
                    ))
                    .child(button(
                        "reverse",
                        "Reverse",
                        choice(self.reverse),
                        self.reverse.then_some(Icon::Check),
                        true,
                        c,
                        cx.listener(|form, _, _, cx| {
                            form.reverse = true;
                            cx.notify();
                        }),
                    )),
            );
        }
        controls
    }

    fn endpoints(&self, c: Colors) -> Div {
        let endpoint = |label, host, port| {
            column()
                .flex_1()
                .gap(px(10.))
                .p(px(14.))
                .rounded(px(9.))
                .border_1()
                .border_color(c.line)
                .bg(c.sidebar)
                .child(heading(label, 14.))
                .child(
                    row()
                        .gap(px(10.))
                        .child(input("Host", host, c).flex_1())
                        .child(input("Port", port, c).w(px(90.))),
                )
        };
        let (from, to) = if self.reverse {
            (
                endpoint("Listen on server", &self.remote_host, &self.remote_port),
                endpoint(
                    "Forward to this computer",
                    &self.client_host,
                    &self.client_port,
                ),
            )
        } else {
            (
                endpoint(
                    "Listen on this computer",
                    &self.client_host,
                    &self.client_port,
                ),
                endpoint("Forward to server", &self.remote_host, &self.remote_port),
            )
        };
        row()
            .gap(px(12.))
            .child(from)
            .child(icon(Icon::Arrow, c.accent))
            .child(to)
    }

    fn gateway(&self, c: Colors, cx: &mut Context<Self>) -> Div {
        let select = row()
            .gap(px(6.))
            .child(button(
                "guacamole",
                "Guacamole",
                choice(!self.fortigate),
                None,
                true,
                c,
                cx.listener(|form, _, window, cx| form.set_gateway(false, window, cx)),
            ))
            .child(button(
                "fortigate",
                "FortiGate",
                choice(self.fortigate),
                None,
                true,
                c,
                cx.listener(|form, _, window, cx| form.set_gateway(true, window, cx)),
            ));
        let os = row()
            .gap(px(6.))
            .child(button(
                "linux",
                "Linux",
                choice(!self.windows && !self.fortigate),
                None,
                !self.fortigate,
                c,
                cx.listener(|form, _, _, cx| {
                    form.windows = false;
                    cx.notify();
                }),
            ))
            .child(button(
                "windows",
                "Windows",
                choice(self.windows || self.fortigate),
                None,
                true,
                c,
                cx.listener(|form, _, _, cx| {
                    form.windows = true;
                    cx.notify();
                }),
            ));
        column()
            .gap(px(13.))
            .child(
                row()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        row()
                            .gap(px(10.))
                            .child(caption("Gateway", c))
                            .child(select),
                    )
                    .child(row().gap(px(10.)).child(caption("Server OS", c)).child(os)),
            )
            .child(input(
                if self.fortigate {
                    "Portal URL"
                } else {
                    "Guacamole connection URL"
                },
                &self.gateway_url,
                c,
            ))
            .child(
                row()
                    .gap(px(14.))
                    .child(input("Gateway user", &self.gateway_user, c).flex_1())
                    .child(input("Gateway password", &self.password, c).flex_1()),
            )
            .when(self.fortigate, |d| {
                d.child(
                    row()
                        .gap(px(14.))
                        .child(input("SSH server", &self.server_host, c).flex_1())
                        .child(input("Server user", &self.server_user, c).flex_1())
                        .child(input("Server password", &self.server_password, c).flex_1()),
                )
            })
    }

    fn set_gateway(&mut self, fortigate: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.fortigate == fortigate {
            return;
        }
        self.fortigate = fortigate;
        self.gateway_url.update(cx, |f, _| {
            f.hint = if fortigate {
                "https://gateway.example.org/"
            } else {
                GUACAMOLE_HINT
            };
        });
        self.error = None;
        for input in [&self.password, &self.server_password, &self.gateway_url] {
            input.update(cx, |field, cx| field.set("", window, cx));
        }
        cx.notify();
    }
}

impl Render for Form {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::from(window);
        let mut body = column()
            .max_w(px(780.))
            .w_full()
            .gap(px(18.))
            .p(px(24.))
            .child(self.options(c, cx))
            .child(self.endpoints(c))
            .child(self.gateway(c, cx))
            .child(row().child(button(
                "advanced",
                "Advanced options",
                Kind::Quiet,
                Some(if self.advanced {
                    Icon::Expand
                } else {
                    Icon::Chevron
                }),
                true,
                c,
                cx.listener(|form, _, _, cx| {
                    form.advanced = !form.advanced;
                    cx.notify();
                }),
            )));
        if self.advanced {
            body = body.child(
                row()
                    .gap(px(12.))
                    .when(self.fortigate, |r| {
                        r.child(input("SSH port", &self.server_port, c).w(px(100.)))
                    })
                    .child(input("CA certificate", &self.ca_file, c).flex_1()),
            );
        }
        column()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|form, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && !form.starting {
                    cx.emit(FormEvent::Cancelled);
                    cx.stop_propagation();
                }
            }))
            .child(
                row()
                    .h(px(66.))
                    .flex_none()
                    .px(px(26.))
                    .gap(px(14.))
                    .border_b_1()
                    .border_color(c.line)
                    .child(heading("New bridge", 22.)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .id("new-scroll")
                    .overflow_y_scroll()
                    .child(row().justify_center().child(body)),
            )
            .when_some(self.error.clone(), |d, error| {
                d.child(
                    div()
                        .px(px(26.))
                        .py(px(8.))
                        .bg(c.danger_bg)
                        .text_color(c.danger)
                        .child(error),
                )
            })
            .child(
                row()
                    .flex_none()
                    .h(px(68.))
                    .px(px(26.))
                    .gap(px(10.))
                    .border_t_1()
                    .border_color(c.line)
                    .child(button(
                        "copy-command",
                        if self.copied {
                            "Copied"
                        } else {
                            "Copy command"
                        },
                        Kind::Quiet,
                        Some(Icon::Copy),
                        !self.starting,
                        c,
                        cx.listener(|form, _, w, cx| form.submit(true, w, cx)),
                    ))
                    .child(caption("Passwords stay out of copied commands.", c).flex_1())
                    .child(button(
                        "cancel",
                        "Cancel",
                        Kind::Normal,
                        None,
                        !self.starting,
                        c,
                        cx.listener(|_, _, _, cx| cx.emit(FormEvent::Cancelled)),
                    ))
                    .child(button(
                        "start",
                        if self.starting {
                            "Starting…"
                        } else {
                            "Start bridge"
                        },
                        Kind::Primary,
                        None,
                        !self.starting,
                        c,
                        cx.listener(|form, _, w, cx| form.submit(false, w, cx)),
                    )),
            )
    }
}

fn input(label: &'static str, field: &Input, c: Colors) -> Div {
    column()
        .gap(px(6.))
        .child(caption(label, c))
        .child(field.clone())
}
fn choice(active: bool) -> Kind {
    if active { Kind::Selected } else { Kind::Normal }
}
fn quote(value: &str, powershell: bool) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "_-./:".contains(ch))
    {
        return value.into();
    }
    let apostrophe = if powershell { "''" } else { "'\\''" };
    format!("'{}'", value.replace('\'', apostrophe))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn copied_commands_quote_shell_metacharacters() {
        assert_eq!(quote("O'Neil $(id)", false), "'O'\\''Neil $(id)'");
        assert_eq!(quote("O'Neil $(id)", true), "'O''Neil $(id)'");
        assert_eq!(
            quote("https://example/#/client/YQ==", false),
            "'https://example/#/client/YQ=='"
        );
    }
}
