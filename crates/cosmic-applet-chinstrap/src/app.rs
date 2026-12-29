//! Native `libcosmic` panel applet UI for Chinstrap OS.

use crate::client::{
    decide_approval, kill_sandbox, poll_status, resolve_control_socket_path, ControlSnapshot,
};
use cosmic::iced::futures::SinkExt;
use cosmic::iced::platform_specific::shell::wayland::commands::popup::{destroy_popup, get_popup};
use cosmic::iced::{window::Id, Alignment, Length, Limits, Subscription};
use cosmic::prelude::*;
use cosmic::widget;
use std::path::PathBuf;
use std::time::Duration;

const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Panel applet state synchronized with `chinstrap-agentd`.
pub struct ChinstrapApplet {
    core: cosmic::Core,
    popup: Option<Id>,
    socket_path: PathBuf,
    online: bool,
    last_error: Option<String>,
    snapshot: ControlSnapshot,
}

/// Messages processed by [`ChinstrapApplet`].
#[derive(Debug, Clone)]
pub enum Message {
    TogglePopup,
    PopupClosed(Id),
    StatusUpdated(Result<ControlSnapshot, String>),
    KillSandbox(String),
    ApproveProposal(String),
    DenyProposal(String),
    ActionFinished(Result<(), String>),
}

impl ChinstrapApplet {
    fn status_icon_name(&self) -> &'static str {
        if !self.online {
            "security-low-symbolic"
        } else if !self.snapshot.approvals.is_empty() {
            "dialog-warning-symbolic"
        } else if !self.snapshot.sandboxes.is_empty() {
            "security-high-symbolic"
        } else {
            "security-medium-symbolic"
        }
    }

    fn refresh_task(&self) -> Task<cosmic::Action<Message>> {
        let socket_path = self.socket_path.clone();
        Task::perform(
            async move { poll_status(&socket_path).await.map_err(|e| e.to_string()) },
            |res| cosmic::Action::App(Message::StatusUpdated(res)),
        )
    }
}

impl cosmic::Application for ChinstrapApplet {
    type Executor = cosmic::executor::Default;
    type Flags = ();
    type Message = Message;

    const APP_ID: &'static str = "org.chinstrap-os.Applet";

    fn core(&self) -> &cosmic::Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut cosmic::Core {
        &mut self.core
    }

    fn init(
        core: cosmic::Core,
        _flags: Self::Flags,
    ) -> (Self, Task<cosmic::Action<Self::Message>>) {
        let app = Self {
            core,
            popup: None,
            socket_path: resolve_control_socket_path(),
            online: false,
            last_error: None,
            snapshot: ControlSnapshot::default(),
        };
        let initial = app.refresh_task();
        (app, initial)
    }

    fn on_close_requested(&self, id: Id) -> Option<Message> {
        Some(Message::PopupClosed(id))
    }

    fn view(&self) -> Element<'_, Self::Message> {
        self.core
            .applet
            .icon_button(self.status_icon_name())
            .on_press(Message::TogglePopup)
            .into()
    }

    fn view_window(&self, _id: Id) -> Element<'_, Self::Message> {
        let mut content = widget::Column::new().spacing(10).padding(12);

        // Header / daemon health
        let header_text = if !self.online {
            "Chinstrap Sandboxes — agentd offline".to_string()
        } else if !self.snapshot.approvals.is_empty() {
            format!(
                "Chinstrap: {} active, {} pending",
                self.snapshot.sandboxes.len(),
                self.snapshot.approvals.len()
            )
        } else {
            format!("Chinstrap: {} active", self.snapshot.sandboxes.len())
        };
        content = content.push(widget::text::title4(header_text));

        if let Some(err) = self.last_error.as_deref() {
            content = content.push(widget::text::caption(err));
        }

        if !self.online {
            content = content.push(widget::text(
                "Unable to connect to chinstrap-agentd control.sock.",
            ));
            return self.core.applet.popup_container(content).into();
        }

        content = content.push(widget::divider::horizontal::default());

        // Active Sandboxes section
        content = content.push(widget::text::heading("Active Sandboxes"));
        if self.snapshot.sandboxes.is_empty() {
            content = content.push(widget::text("No active sandboxes."));
        } else {
            for sb in &self.snapshot.sandboxes {
                let short_id = if sb.instance_id.len() > 8 {
                    &sb.instance_id[..8]
                } else {
                    &sb.instance_id
                };
                let kind_label = if sb.kind.is_empty() {
                    "sandbox"
                } else {
                    sb.kind.as_str()
                };
                let ws_line = sb
                    .workspace
                    .as_deref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "no workspace".to_string());

                let egress_label = match (sb.egress_profile.as_deref(), sb.blocked_egress_count) {
                    (Some(prof), 0) => format!(" · egress: {prof}"),
                    (Some(prof), n) => format!(" · egress: {prof} ({n} blocked)"),
                    (None, 0) => String::new(),
                    (None, n) => format!(" · {n} egress blocked"),
                };

                let info_col = widget::Column::new()
                    .spacing(2)
                    .width(Length::Fill)
                    .push(widget::text::body(format!("[{kind_label}] {}", sb.image)))
                    .push(widget::text::caption(format!(
                        "{short_id} · {ws_line}{egress_label}"
                    )));

                let kill_btn = widget::button::destructive("Kill")
                    .on_press(Message::KillSandbox(sb.instance_id.clone()));

                let row = widget::Row::new()
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .push(info_col)
                    .push(kill_btn);

                content = content.push(row);
            }
        }

        content = content.push(widget::divider::horizontal::default());

        // Pending Approvals section
        content = content.push(widget::text::heading("Pending Approvals"));
        if self.snapshot.approvals.is_empty() {
            content = content.push(widget::text("No pending approvals."));
        } else {
            for ap in &self.snapshot.approvals {
                let actions = widget::Row::new()
                    .spacing(8)
                    .push(
                        widget::button::suggested("Approve")
                            .on_press(Message::ApproveProposal(ap.request_id.clone())),
                    )
                    .push(
                        widget::button::destructive("Deny")
                            .on_press(Message::DenyProposal(ap.request_id.clone())),
                    );

                let card = widget::Column::new()
                    .spacing(4)
                    .push(widget::text::body(format!("~/.config/{}", ap.target_file)))
                    .push(widget::text::caption(ap.summary.clone()))
                    .push(actions);

                content = content.push(card);
            }
        }

        self.core.applet.popup_container(content).into()
    }

    fn subscription(&self) -> Subscription<Self::Message> {
        Subscription::run(|| {
            cosmic::iced::stream::channel(
                8,
                move |mut tx: cosmic::iced::futures::channel::mpsc::Sender<Message>| async move {
                    let socket_path = resolve_control_socket_path();
                    let mut ticker = tokio::time::interval(POLL_INTERVAL);
                    loop {
                        ticker.tick().await;
                        let result = poll_status(&socket_path).await.map_err(|e| e.to_string());
                        if tx.send(Message::StatusUpdated(result)).await.is_err() {
                            break;
                        }
                    }
                },
            )
        })
    }

    fn update(&mut self, message: Self::Message) -> Task<cosmic::Action<Self::Message>> {
        match message {
            Message::TogglePopup => {
                if let Some(id) = self.popup.take() {
                    return destroy_popup(id);
                }
                let new_id = Id::unique();
                self.popup.replace(new_id);
                let mut popup_settings = self.core.applet.get_popup_settings(
                    self.core.main_window_id().unwrap(),
                    new_id,
                    None,
                    None,
                    None,
                );
                popup_settings.positioner.size_limits = Limits::NONE
                    .min_width(340.0)
                    .max_width(440.0)
                    .min_height(180.0)
                    .max_height(800.0);
                return get_popup(popup_settings);
            }
            Message::PopupClosed(id) => {
                if self.popup.as_ref() == Some(&id) {
                    self.popup = None;
                }
            }
            Message::StatusUpdated(Ok(snapshot)) => {
                self.online = true;
                self.last_error = None;
                self.snapshot = snapshot;
            }
            Message::StatusUpdated(Err(err)) => {
                self.online = false;
                self.last_error = Some(err);
                self.snapshot = ControlSnapshot::default();
            }
            Message::KillSandbox(instance_id) => {
                let socket_path = self.socket_path.clone();
                return Task::perform(
                    async move {
                        kill_sandbox(&socket_path, &instance_id)
                            .await
                            .map(|_| ())
                            .map_err(|e| e.to_string())
                    },
                    |res| cosmic::Action::App(Message::ActionFinished(res)),
                );
            }
            Message::ApproveProposal(request_id) => {
                let socket_path = self.socket_path.clone();
                return Task::perform(
                    async move {
                        decide_approval(&socket_path, &request_id, true)
                            .await
                            .map(|_| ())
                            .map_err(|e| e.to_string())
                    },
                    |res| cosmic::Action::App(Message::ActionFinished(res)),
                );
            }
            Message::DenyProposal(request_id) => {
                let socket_path = self.socket_path.clone();
                return Task::perform(
                    async move {
                        decide_approval(&socket_path, &request_id, false)
                            .await
                            .map(|_| ())
                            .map_err(|e| e.to_string())
                    },
                    |res| cosmic::Action::App(Message::ActionFinished(res)),
                );
            }
            Message::ActionFinished(Ok(())) => {
                self.last_error = None;
                return self.refresh_task();
            }
            Message::ActionFinished(Err(err)) => {
                self.last_error = Some(err);
                return self.refresh_task();
            }
        }
        Task::none()
    }

    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        Some(cosmic::applet::style())
    }
}
