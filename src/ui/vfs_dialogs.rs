//! Shared modal dialog state and views for connecting to servers and answering
//! `io.github.meridian_de.Spiral.Vfs1.Prompt` challenges in browser and chooser windows.

use std::sync::{Arc, Mutex};

use futures_channel::oneshot;
use meridian_style::DIM;
use meridian_toolkit::{
    Answer, Font, Insets, Secret, View, WidgetInput, WidgetLayout, WidgetLook, alert, button,
    column, combo_row, entry, entry_row, form_dialog, icon_button, label, password_entry, row,
    section, switch_row,
};
use spiral_vfs_common::{AuthScope, HostKeyStatus, PromptReply, PromptRequest, RemoteUri};

use crate::location::Location;
use crate::tr;
use crate::vfs::{self, AddressError, ParsedAddress};

const EXAMPLE_SCHEMES: &str = "smb://, sftp://, ssh://, dav://, davs://, mtp://, nfs://";

#[derive(Debug, Clone, Default)]
pub struct ConnectServerState {
    pub address: String,
    pub busy: bool,
    pub error: Option<String>,
}

pub(crate) enum ConnectOutcome {
    Stay,
    Cancel,
    Forget(String),
    Navigate(Location),
    Mount(RemoteUri),
}

impl ConnectServerState {
    pub(crate) fn apply(&mut self, action: ConnectAction) -> ConnectOutcome {
        match action {
            ConnectAction::Input(text) => {
                self.address = text;
                self.error = None;
                ConnectOutcome::Stay
            }
            ConnectAction::PickRecent(uri) => {
                self.address = uri;
                self.error = None;
                self.submit()
            }
            ConnectAction::ForgetRecent(uri) => ConnectOutcome::Forget(uri),
            ConnectAction::Submit => self.submit(),
            ConnectAction::Cancel => ConnectOutcome::Cancel,
        }
    }

    fn submit(&mut self) -> ConnectOutcome {
        if self.busy {
            return ConnectOutcome::Stay;
        }
        let parsed = match vfs::validate_server_address(&self.address) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.error = Some(err.message());
                return ConnectOutcome::Stay;
            }
        };
        if parsed.uri.is_host_only() {
            return ConnectOutcome::Navigate(Location::RemoteHost(parsed.uri));
        }
        if let Some((_, mounted)) = vfs::cached_mount_for_uri(&parsed.uri) {
            return ConnectOutcome::Navigate(Location::Path(mounted));
        }
        self.busy = true;
        self.error = None;
        ConnectOutcome::Mount(parsed.uri)
    }
}

#[derive(Debug, Clone)]
pub enum ConnectAction {
    Input(String),
    Submit,
    PickRecent(String),
    ForgetRecent(String),
    Cancel,
}

#[derive(Debug, Clone)]
pub enum PromptAction {
    Username(String),
    Domain(String),
    Password(Secret),
    ToggleAnonymous,
    Scope(AuthScope),
    ToggleRemember,
    Submit,
    Retry,
    Cancel,
}

#[derive(Clone)]
pub struct VfsPromptState {
    pub request: PromptRequest,
    pub username: String,
    pub domain: String,
    pub password: Secret,
    pub anonymous: bool,
    pub scope: AuthScope,
    pub remember: bool,
    reply: Arc<Mutex<Option<oneshot::Sender<PromptReply>>>>,
}

impl std::fmt::Debug for VfsPromptState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VfsPromptState")
            .field("kind", &self.request.kind())
            .field("username", &self.username)
            .field("domain", &self.domain)
            .field("anonymous", &self.anonymous)
            .field("scope", &self.scope)
            .field("remember", &self.remember)
            .finish_non_exhaustive()
    }
}

impl VfsPromptState {
    pub(crate) fn new(request: PromptRequest, reply: oneshot::Sender<PromptReply>) -> Self {
        let (username, domain, scope, remember) = match &request {
            PromptRequest::Credentials {
                username,
                domain,
                default_scope,
                ..
            } => (username.clone(), domain.clone(), *default_scope, false),
            PromptRequest::HostKey { status, .. } => (
                String::new(),
                String::new(),
                AuthScope::Forget,
                *status == HostKeyStatus::Unknown,
            ),
            PromptRequest::TlsCertificate { .. } => {
                (String::new(), String::new(), AuthScope::Forget, false)
            }
            PromptRequest::DeviceTrust { .. } => {
                (String::new(), String::new(), AuthScope::Forget, false)
            }
        };
        Self {
            request,
            username,
            domain,
            password: Secret::default(),
            anonymous: false,
            scope,
            remember,
            reply: Arc::new(Mutex::new(Some(reply))),
        }
    }

    pub(crate) fn title(&self) -> String {
        match &self.request {
            PromptRequest::Credentials { .. } => tr!("authentication-required"),
            PromptRequest::HostKey {
                status: HostKeyStatus::Unknown,
                ..
            } => tr!("unknown-host-key-title"),
            PromptRequest::HostKey {
                status: HostKeyStatus::Changed,
                ..
            } => tr!("changed-host-key-title"),
            PromptRequest::TlsCertificate { .. } => tr!("untrusted-certificate-title"),
            PromptRequest::DeviceTrust { device_name, .. } => {
                tr!("unlock-device-title", name = device_name.as_str())
            }
        }
    }

    /// Applies an edit or terminal decision. Returns `true` once a reply is sent.
    pub(crate) fn apply(&mut self, action: PromptAction) -> bool {
        match action {
            PromptAction::Username(value) => self.username = value,
            PromptAction::Domain(value) => self.domain = value,
            PromptAction::Password(secret) => self.password = secret,
            PromptAction::ToggleAnonymous => self.anonymous = !self.anonymous,
            PromptAction::Scope(scope) => self.scope = scope,
            PromptAction::ToggleRemember => self.remember = !self.remember,
            PromptAction::Submit => {
                let response = self.build_accept_reply();
                self.send(response);
                return true;
            }
            PromptAction::Retry => {
                self.send(PromptReply::Retry);
                return true;
            }
            PromptAction::Cancel => {
                self.cancel();
                return true;
            }
        }
        false
    }

    pub(crate) fn cancel(&self) {
        self.send(PromptReply::Cancel);
    }

    fn build_accept_reply(&self) -> PromptReply {
        match &self.request {
            PromptRequest::Credentials { .. } => PromptReply::Credentials {
                username: if self.anonymous {
                    String::new()
                } else {
                    self.username.clone()
                },
                domain: if self.anonymous {
                    String::new()
                } else {
                    self.domain.clone()
                },
                password: if self.anonymous {
                    String::new()
                } else {
                    self.password.as_str().to_owned()
                },
                anonymous: self.anonymous,
                scope: if self.anonymous {
                    AuthScope::Forget
                } else {
                    self.scope
                },
            },
            PromptRequest::HostKey { status, .. } => PromptReply::Accept {
                // Never persist a changed host key automatically in place of an existing record.
                remember: *status == HostKeyStatus::Unknown && self.remember,
            },
            PromptRequest::TlsCertificate { .. } => PromptReply::Accept {
                remember: self.remember,
            },
            PromptRequest::DeviceTrust { .. } => PromptReply::Retry,
        }
    }

    fn send(&self, reply: PromptReply) {
        if let Ok(mut slot) = self.reply.lock()
            && let Some(sender) = slot.take()
        {
            let _ = sender.send(reply);
        }
    }
}

fn dialog_insets() -> Insets {
    Insets {
        top: 0.0,
        right: 20.0,
        bottom: 16.0,
        left: 20.0,
    }
}

fn connect_feedback<M: 'static>(
    state: &ConnectServerState,
    validation: &Result<ParsedAddress, AddressError>,
) -> Vec<View<M>> {
    let mut notes = vec![
        label(tr!("supported-server-addresses", schemes = EXAMPLE_SCHEMES))
            .font(Font::SMALL)
            .opacity(DIM)
            .wrap()
            .into(),
    ];
    if matches!(validation, Ok(parsed) if parsed.is_cleartext) {
        notes.push(
            label(tr!("dav-cleartext-notice"))
                .font(Font::SMALL)
                .color(meridian_toolkit::paint::WARNING_TEXT)
                .wrap()
                .into(),
        );
    }
    let error_text = state.error.clone().or_else(|| match validation {
        Err(AddressError::Empty) | Ok(_) => None,
        Err(err) => Some(err.message()),
    });
    if let Some(msg) = error_text {
        notes.push(
            label(msg)
                .font(Font::SMALL)
                .color(meridian_toolkit::paint::ERROR_TEXT)
                .wrap()
                .into(),
        );
    }
    notes
}

fn recent_servers_section<M: Clone + 'static>(
    recent: &[String],
    busy: bool,
    map: &impl Fn(ConnectAction) -> M,
) -> Option<View<M>> {
    if recent.is_empty() {
        return None;
    }
    let rows = recent.iter().map(|uri| {
        let open_btn = button(uri.clone())
            .flat()
            .expand_width()
            .enabled(!busy)
            .on_press_maybe((!busy).then(|| map(ConnectAction::PickRecent(uri.clone()))));
        let forget_btn = icon_button("list-remove-symbolic", tr!("forget-this-server"))
            .flat()
            .small()
            .enabled(!busy)
            .on_press_maybe((!busy).then(|| map(ConnectAction::ForgetRecent(uri.clone()))));
        View::from(row![open_btn, forget_btn].spacing(6.0))
    });
    Some(View::from(section(tr!("recent-servers")).rows(rows)))
}

pub(crate) fn connect_server_dialog<M: Clone + 'static>(
    state: &ConnectServerState,
    recent: &[String],
    map: impl Fn(ConnectAction) -> M + Clone + 'static,
) -> View<M> {
    let validation = vfs::validate_server_address(&state.address);
    let can_submit = validation.is_ok() && !state.busy;
    let on_input = map.clone();
    let mut address_field = entry(&state.address)
        .on_input(move |text| on_input(ConnectAction::Input(text)))
        .autofocus();
    if can_submit {
        address_field = address_field.on_submit(map(ConnectAction::Submit));
    }
    let content = column![
        entry_row(tr!("server-address"), address_field),
        ..connect_feedback(state, &validation),
        ..recent_servers_section(recent, state.busy, &map),
    ]
    .spacing(10.0)
    .margin(dialog_insets());
    let submit_label = if state.busy {
        tr!("connecting")
    } else {
        tr!("connect")
    };
    form_dialog(tr!("connect-to-server"), content)
        .width(500.0)
        .cancel(tr!("cancel"), map(ConnectAction::Cancel))
        .confirm(submit_label, can_submit.then(|| map(ConnectAction::Submit)))
        .no_scrim()
        .into()
}

fn device_trust_dialog<M: Clone + 'static>(
    device_name: &str,
    message: &str,
    map: impl Fn(PromptAction) -> M,
) -> View<M> {
    let body = if message.is_empty() {
        tr!("unlock-device-default-body")
    } else {
        message.to_owned()
    };
    alert(tr!("unlock-device-title", name = device_name))
        .body(body)
        .answer(tr!("cancel"), Answer::Plain, map(PromptAction::Cancel))
        .answer(
            tr!("try-again"),
            Answer::Suggested,
            map(PromptAction::Retry),
        )
        .no_scrim()
        .into()
}

pub(crate) fn vfs_prompt_dialog<M: Clone + 'static>(
    state: &VfsPromptState,
    map: impl Fn(PromptAction) -> M + Clone + 'static,
) -> View<M> {
    match &state.request {
        PromptRequest::Credentials {
            uri,
            message,
            allow_anonymous,
            show_domain,
            ..
        } => credentials_dialog(state, uri, message, *allow_anonymous, *show_domain, map),
        PromptRequest::HostKey {
            host,
            port,
            status,
            algorithm,
            sha256_fingerprint: fingerprint,
            ..
        } => host_key_dialog(state, host, *port, *status, algorithm, fingerprint, map),
        PromptRequest::TlsCertificate {
            host,
            port,
            subject,
            issuer,
            sha256_fingerprint: fingerprint,
            reason,
            ..
        } => tls_certificate_dialog(
            state,
            host,
            *port,
            subject,
            issuer,
            fingerprint,
            reason,
            map,
        ),
        PromptRequest::DeviceTrust {
            device_name,
            message,
            ..
        } => device_trust_dialog(device_name, message, map),
    }
}

fn scope_index(scope: AuthScope) -> usize {
    match scope {
        AuthScope::Forget => 0,
        AuthScope::Session => 1,
        AuthScope::Remember => 2,
    }
}

fn index_scope(index: usize) -> AuthScope {
    match index {
        1 => AuthScope::Session,
        2 => AuthScope::Remember,
        _ => AuthScope::Forget,
    }
}

fn credential_fields<M: Clone + 'static>(
    state: &VfsPromptState,
    show_domain: bool,
    map: &impl Fn(PromptAction) -> M,
    map_owned: impl Fn(PromptAction) -> M + Clone + 'static,
) -> Vec<View<M>> {
    let on_user = map_owned.clone();
    let user_field = entry(&state.username)
        .on_input(move |text| on_user(PromptAction::Username(text)))
        .on_submit(map(PromptAction::Submit))
        .autofocus();
    let mut rows: Vec<View<M>> = vec![entry_row(tr!("username"), user_field).into()];
    if show_domain {
        let on_domain = map_owned.clone();
        let domain_field = entry(&state.domain)
            .on_input(move |text| on_domain(PromptAction::Domain(text)))
            .on_submit(map(PromptAction::Submit));
        rows.push(entry_row(tr!("domain"), domain_field).into());
    }
    let on_pass = map_owned.clone();
    let pass_field = password_entry(&state.password)
        .revealable()
        .on_password_input(move |secret| on_pass(PromptAction::Password(secret)))
        .on_submit(map(PromptAction::Submit));
    rows.push(entry_row(tr!("password"), pass_field).into());
    rows.push(
        combo_row(
            tr!("remember-password"),
            &[
                tr!("forget-immediately"),
                tr!("remember-until-logout"),
                tr!("remember-forever"),
            ],
            scope_index(state.scope),
            move |idx| map_owned(PromptAction::Scope(index_scope(idx))),
        )
        .into(),
    );
    rows
}

fn credentials_dialog<M: Clone + 'static>(
    state: &VfsPromptState,
    uri: &str,
    message: &str,
    allow_anonymous: bool,
    show_domain: bool,
    map: impl Fn(PromptAction) -> M + Clone + 'static,
) -> View<M> {
    let prompt_text = if message.is_empty() {
        tr!("connect-to-uri", uri = uri)
    } else {
        message.to_owned()
    };
    let mut rows: Vec<View<M>> = vec![label(prompt_text).wrap().opacity(DIM).into()];
    if allow_anonymous {
        rows.push(
            switch_row(
                tr!("connect-anonymously"),
                state.anonymous,
                map(PromptAction::ToggleAnonymous),
            )
            .into(),
        );
    }
    if !state.anonymous {
        rows.extend(credential_fields(state, show_domain, &map, map.clone()));
    }
    let content = column(rows).spacing(10.0).margin(dialog_insets());
    form_dialog(tr!("authentication-required"), content)
        .width(440.0)
        .cancel(tr!("cancel"), map(PromptAction::Cancel))
        .confirm(tr!("connect"), Some(map(PromptAction::Submit)))
        .no_scrim()
        .into()
}

fn detail_line<M: 'static>(heading: String, value: &str) -> View<M> {
    column![
        label(heading).font(Font::SMALL).opacity(DIM),
        label(value.to_owned()).font(Font::SMALL).wrap(),
    ]
    .spacing(2.0)
    .into()
}

fn host_key_dialog<M: Clone + 'static>(
    state: &VfsPromptState,
    host: &str,
    port: u16,
    status: HostKeyStatus,
    algorithm: &str,
    fingerprint: &str,
    map: impl Fn(PromptAction) -> M + Clone + 'static,
) -> View<M> {
    if status == HostKeyStatus::Changed {
        let body = format!(
            "{}\n\n{}: {algorithm}\n{}: {fingerprint}",
            tr!("changed-host-key-body", host = host, port = port),
            tr!("key-algorithm"),
            tr!("sha256-fingerprint"),
        );
        return alert(tr!("changed-host-key-title"))
            .body(body)
            .answer(tr!("cancel"), Answer::Plain, map(PromptAction::Cancel))
            .answer(
                tr!("connect-anyway"),
                Answer::Destructive,
                map(PromptAction::Submit),
            )
            .no_scrim()
            .into();
    }
    let content = column![
        label(tr!("unknown-host-key-body", host = host, port = port))
            .wrap()
            .opacity(DIM),
        detail_line(tr!("key-algorithm"), algorithm),
        detail_line(tr!("sha256-fingerprint"), fingerprint),
        switch_row(
            tr!("remember-host-key"),
            state.remember,
            map(PromptAction::ToggleRemember),
        ),
    ]
    .spacing(10.0)
    .margin(dialog_insets());
    form_dialog(tr!("unknown-host-key-title"), content)
        .width(460.0)
        .cancel(tr!("cancel"), map(PromptAction::Cancel))
        .confirm(tr!("connect"), Some(map(PromptAction::Submit)))
        .no_scrim()
        .into()
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors TlsCertificate wire fields"
)]
fn tls_certificate_dialog<M: Clone + 'static>(
    state: &VfsPromptState,
    host: &str,
    port: u16,
    subject: &str,
    issuer: &str,
    fingerprint: &str,
    reason: &str,
    map: impl Fn(PromptAction) -> M + Clone + 'static,
) -> View<M> {
    let content = column![
        label(tr!(
            "untrusted-certificate-body",
            host = host,
            port = port,
            reason = reason
        ))
        .wrap()
        .opacity(DIM),
        detail_line(tr!("certificate-subject"), subject),
        detail_line(tr!("certificate-issuer"), issuer),
        detail_line(tr!("sha256-fingerprint"), fingerprint),
        switch_row(
            tr!("remember-certificate"),
            state.remember,
            map(PromptAction::ToggleRemember),
        ),
    ]
    .spacing(10.0)
    .margin(dialog_insets());
    form_dialog(tr!("untrusted-certificate-title"), content)
        .width(460.0)
        .cancel(tr!("cancel"), map(PromptAction::Cancel))
        .confirm(tr!("connect"), Some(map(PromptAction::Submit)))
        .no_scrim()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_prompt_tracks_scope_and_anonymous_mode() {
        let (tx, mut rx) = oneshot::channel();
        let req = PromptRequest::Credentials {
            uri: "smb://nas.local/media".into(),
            message: "Sign in".into(),
            username: "ada".into(),
            domain: "WORKGROUP".into(),
            allow_anonymous: true,
            show_domain: true,
            default_scope: AuthScope::Session,
        };
        let mut state = VfsPromptState::new(req, tx);
        assert_eq!(state.username, "ada");
        assert_eq!(state.scope, AuthScope::Session);
        assert!(!state.apply(PromptAction::Scope(AuthScope::Remember)));
        assert!(!state.apply(PromptAction::Password(Secret::from("pw"))));
        assert!(state.apply(PromptAction::Submit));
        assert_eq!(
            rx.try_recv().unwrap(),
            Some(PromptReply::Credentials {
                username: "ada".into(),
                domain: "WORKGROUP".into(),
                password: "pw".into(),
                anonymous: false,
                scope: AuthScope::Remember,
            })
        );

        let (tx, mut rx) = oneshot::channel();
        let req = PromptRequest::Credentials {
            uri: "smb://nas.local/pub".into(),
            message: String::new(),
            username: "ada".into(),
            domain: "WORKGROUP".into(),
            allow_anonymous: true,
            show_domain: false,
            default_scope: AuthScope::Remember,
        };
        let mut anon = VfsPromptState::new(req, tx);
        anon.apply(PromptAction::ToggleAnonymous);
        assert!(anon.apply(PromptAction::Submit));
        assert_eq!(
            rx.try_recv().unwrap(),
            Some(PromptReply::Credentials {
                username: String::new(),
                domain: String::new(),
                password: String::new(),
                anonymous: true,
                scope: AuthScope::Forget,
            })
        );
    }

    #[test]
    fn changed_host_key_never_requests_remember() {
        let (tx, mut rx) = oneshot::channel();
        let req = PromptRequest::HostKey {
            uri: "sftp://box.local/".into(),
            host: "box.local".into(),
            port: 22,
            status: HostKeyStatus::Changed,
            algorithm: "ssh-ed25519".into(),
            public_key: "AAAA".into(),
            sha256_fingerprint: "SHA256:abc".into(),
        };
        let mut state = VfsPromptState::new(req, tx);
        assert!(!state.remember);
        state.apply(PromptAction::ToggleRemember);
        assert!(state.apply(PromptAction::Submit));
        assert_eq!(
            rx.try_recv().unwrap(),
            Some(PromptReply::Accept { remember: false })
        );

        let (tx, mut rx) = oneshot::channel();
        let req = PromptRequest::HostKey {
            uri: "sftp://box.local/".into(),
            host: "box.local".into(),
            port: 22,
            status: HostKeyStatus::Unknown,
            algorithm: "ssh-ed25519".into(),
            public_key: "AAAA".into(),
            sha256_fingerprint: "SHA256:abc".into(),
        };
        let mut unknown = VfsPromptState::new(req, tx);
        assert!(unknown.remember);
        assert!(unknown.apply(PromptAction::Submit));
        assert_eq!(
            rx.try_recv().unwrap(),
            Some(PromptReply::Accept { remember: true })
        );
    }

    #[test]
    fn device_trust_retry_and_cancel_send_expected_replies() {
        let (tx, mut rx) = oneshot::channel();
        let req = PromptRequest::DeviceTrust {
            uri: "mtp://usb-001-002/".into(),
            device_name: "Phone".into(),
            message: "Unlock screen".into(),
        };
        let mut state = VfsPromptState::new(req, tx);
        assert!(state.apply(PromptAction::Retry));
        assert_eq!(rx.try_recv().unwrap(), Some(PromptReply::Retry));

        let (tx, mut rx) = oneshot::channel();
        let req = PromptRequest::DeviceTrust {
            uri: "mtp://usb-001-002/".into(),
            device_name: "Phone".into(),
            message: String::new(),
        };
        let state = VfsPromptState::new(req, tx);
        state.cancel();
        assert_eq!(rx.try_recv().unwrap(), Some(PromptReply::Cancel));
    }
}
