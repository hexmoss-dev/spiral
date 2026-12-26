//! Per-`AppImage` settings dialog for update source configuration, manual update checks,
//! auto-update opt-in, and custom launch arguments and environment variables.

use std::path::PathBuf;

use meridian_toolkit::{
    Align, Insets, Paint, View, Widget, WidgetAccess, WidgetInput, WidgetLayout, WidgetLook,
    button, column, density_metrics, entry, form_dialog, label, list_row, overlay, paint, row,
    section, spinner, switch_row,
};

use super::{dlg_insets, verdict_note};
use crate::appimage::config::ConfigValidationError;
use crate::appimage::{AppImageConfig, AvailableUpdate, UpdateError, elf};
use crate::tr;
use crate::ui::state::{Message, WindowId};

/// Width of the per-`AppImage` settings dialog so full forge release URLs fit without clipping.
const SETTINGS_DIALOG_WIDTH: f32 = 600.0;
const LABEL_COLUMN_WIDTH: f32 = 152.0;
const ROW_SIDE_INSET: f32 = 14.0;
const FIELD_TEXT_INSET: f32 = 10.0;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AppImageUpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate(String),
    Available(Box<AvailableUpdate>),
    Updating,
    Updated(String),
    Error(String),
}

#[derive(Debug, Clone)]
pub struct AppImageSettingsState {
    pub path: PathBuf,
    pub file_name: String,
    pub display_name: String,
    pub config: AppImageConfig,
    pub embedded_url: Option<String>,
    pub status: AppImageUpdateStatus,
    pub generation: u64,
}

impl AppImageSettingsState {
    pub(crate) fn new(
        path: PathBuf,
        file_name: String,
        display_name: String,
        config: AppImageConfig,
        embedded_url: Option<String>,
    ) -> Self {
        Self {
            path,
            file_name,
            display_name,
            config,
            embedded_url,
            status: AppImageUpdateStatus::Idle,
            generation: 0,
        }
    }

    /// Bump the async generation counter and clear transient update state when the
    /// update source or asset filter changes.
    pub(crate) fn reset_update_status(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.status = AppImageUpdateStatus::Idle;
    }
}

pub(super) fn appimage_settings_dialog(
    win_id: WindowId,
    state: &AppImageSettingsState,
) -> View<Message> {
    let validation_err = state.config.validate().err();
    let validation_error = validation_err.map(validation_message);
    let url_invalid = matches!(
        validation_err,
        Some(ConfigValidationError::NonHttpsUrl | ConfigValidationError::InvalidUrl)
    );
    let args_invalid = matches!(
        validation_err,
        Some(ConfigValidationError::InvalidLaunchArgs)
    );
    let env_invalid = matches!(validation_err, Some(ConfigValidationError::InvalidEnvVars));
    let busy = matches!(
        state.status,
        AppImageUpdateStatus::Checking | AppImageUpdateStatus::Updating
    );
    let has_url = !state.config.update_url.trim().is_empty();
    let can_check = !busy && validation_error.is_none() && has_url;
    let can_save = !busy && validation_error.is_none();

    let url_field = entry(&state.config.update_url)
        .placeholder("https://github.com/owner/repo")
        .on_input(move |t| Message::AppImageSettingsUpdateUrl(win_id, t));
    let filter_field = entry(&state.config.asset_pattern)
        .placeholder(elf::default_arch_placeholder())
        .on_input(move |t| Message::AppImageSettingsAssetPattern(win_id, t));
    let auto_switch = switch_row(
        tr!("appimage-auto-update"),
        state.config.auto_update,
        Message::AppImageSettingsToggleAutoUpdate(win_id),
    )
    .subtitle(tr!("appimage-auto-update-description"))
    .enabled(state.config.auto_update || (has_url && validation_error.is_none()));

    let updates_section = section(tr!("appimage-updates-section")).rows([
        wide_entry_row(
            tr!("appimage-update-url"),
            url_field,
            "appimage-update-url",
            url_invalid,
        ),
        wide_entry_row(
            tr!("appimage-asset-filter"),
            filter_field,
            "appimage-asset-filter",
            false,
        ),
        View::from(auto_switch),
        status_action_row(win_id, state, can_check),
    ]);

    let args_field = entry(&state.config.launch_args)
        .placeholder("--ozone-platform=wayland")
        .on_input(move |t| Message::AppImageSettingsLaunchArgs(win_id, t));
    let env_field = entry(&state.config.env_vars)
        .placeholder("KEY=value")
        .on_input(move |t| Message::AppImageSettingsEnvVars(win_id, t));
    let launch_section = section(tr!("appimage-launch-section")).rows([
        wide_entry_row(
            tr!("appimage-launch-args"),
            args_field,
            "appimage-launch-args",
            args_invalid,
        ),
        wide_entry_row(
            tr!("appimage-env-vars"),
            env_field,
            "appimage-env-vars",
            env_invalid,
        ),
    ]);

    let status_error = match &state.status {
        AppImageUpdateStatus::Error(msg) => Some(msg.clone()),
        _ => None,
    };
    let error_note = validation_error
        .or(status_error)
        .map(|msg| verdict_note((msg, true)));

    let content = column![updates_section, launch_section, ..error_note]
        .spacing(12.0)
        .margin(dlg_insets());

    form_dialog(
        tr!(
            "appimage-settings-title",
            name = state.display_name.as_str()
        ),
        content,
    )
    .width(SETTINGS_DIALOG_WIDTH)
    .cancel(tr!("cancel"), Message::DismissDialog(win_id))
    .confirm(
        tr!("save"),
        can_save.then_some(Message::SaveAppImageSettings(win_id)),
    )
    .no_scrim()
    .into()
}

fn wide_entry_row(
    title: String,
    field: impl Into<View<Message>>,
    pill_key: &'static str,
    is_error: bool,
) -> View<Message> {
    let metrics = density_metrics();
    let field = field
        .into()
        .accessible_name(title.clone())
        .align(Align::Fill, Align::Center)
        .expand_width()
        .margin(Insets::x(FIELD_TEXT_INSET));
    let mut pill = overlay![field]
        .min_size(0.0, metrics.regular_button)
        .radius(metrics.regular_button_radius)
        .clip()
        .background(Paint::Foreground(0.1))
        .focus_within()
        .expand_width()
        .key(pill_key);
    if is_error {
        pill = pill.border(1.0, paint::ERROR);
    }
    let title_label = label(title)
        .wrap_words()
        .min_size(LABEL_COLUMN_WIDTH, 0.0)
        .max_width(LABEL_COLUMN_WIDTH)
        .align(Align::Start, Align::Center);
    let inner = row![title_label, pill.align(Align::Fill, Align::Center)]
        .spacing(12.0)
        .min_size(0.0, metrics.row_height - 2.0 * metrics.row_ends)
        .margin(Insets {
            top: metrics.row_ends,
            right: ROW_SIDE_INSET,
            bottom: metrics.row_ends,
            left: ROW_SIDE_INSET,
        });
    overlay![inner].into()
}

fn status_action_row(
    win_id: WindowId,
    state: &AppImageSettingsState,
    can_check: bool,
) -> View<Message> {
    let title = if state.config.current_version.is_empty() {
        tr!("appimage-version-unknown")
    } else {
        tr!(
            "appimage-current-version",
            version = state.config.current_version.as_str()
        )
    };
    let subtitle = status_subtitle(state);
    let action: View<Message> = match &state.status {
        AppImageUpdateStatus::Checking | AppImageUpdateStatus::Updating => spinner(),
        AppImageUpdateStatus::Available(_) => button(tr!("appimage-update-now"))
            .suggested()
            .on_press(Message::ApplyAppImageUpdate(win_id))
            .into(),
        AppImageUpdateStatus::Idle
        | AppImageUpdateStatus::UpToDate(_)
        | AppImageUpdateStatus::Updated(_)
        | AppImageUpdateStatus::Error(_) => button(tr!("appimage-check-for-updates"))
            .enabled(can_check)
            .on_press_maybe(can_check.then_some(Message::CheckAppImageUpdate(win_id)))
            .into(),
    };
    let mut row = list_row(title).suffix(action);
    if !subtitle.is_empty() {
        row = row.subtitle(subtitle);
    }
    row.into()
}

fn status_subtitle(state: &AppImageSettingsState) -> String {
    match &state.status {
        AppImageUpdateStatus::Idle => {
            if state
                .embedded_url
                .as_deref()
                .is_some_and(|url| url == state.config.update_url.trim())
            {
                tr!("appimage-detected-update-source")
            } else {
                String::new()
            }
        }
        AppImageUpdateStatus::Checking => tr!("appimage-checking-updates"),
        AppImageUpdateStatus::UpToDate(ver) => {
            if ver.is_empty() {
                tr!("appimage-up-to-date")
            } else {
                tr!("appimage-up-to-date-version", version = ver.as_str())
            }
        }
        AppImageUpdateStatus::Available(avail) => {
            tr!(
                "appimage-update-available",
                version = avail.version.as_str()
            )
        }
        AppImageUpdateStatus::Updating => tr!("appimage-updating"),
        AppImageUpdateStatus::Updated(ver) => {
            tr!("appimage-updated-to", version = ver.as_str())
        }
        AppImageUpdateStatus::Error(_) => String::new(),
    }
}

fn validation_message(err: ConfigValidationError) -> String {
    match err {
        ConfigValidationError::NonHttpsUrl => tr!("appimage-error-https-only"),
        ConfigValidationError::InvalidUrl => tr!("appimage-error-invalid-url"),
        ConfigValidationError::InvalidLaunchArgs => tr!("appimage-error-invalid-args"),
        ConfigValidationError::InvalidEnvVars => tr!("appimage-error-invalid-env"),
    }
}

/// Format an [`UpdateError`] as a localized, sentence-cased message for UI display.
pub(crate) fn update_error_message(err: &UpdateError) -> String {
    match err {
        UpdateError::NonHttpsUrl => tr!("appimage-error-https-only"),
        UpdateError::InvalidUrl(_) => tr!("appimage-error-invalid-url"),
        UpdateError::TooManyRedirects => tr!("appimage-update-error-redirects"),
        UpdateError::Http(detail) => tr!("appimage-update-error-network", detail = detail.as_str()),
        UpdateError::HttpStatus(404) => tr!("appimage-update-error-not-found"),
        UpdateError::HttpStatus(status) => tr!("appimage-update-error-http", status = *status),
        UpdateError::ResponseTooLarge => tr!("appimage-update-error-too-large"),
        UpdateError::InvalidMetadata(_) => tr!("appimage-update-error-metadata"),
        UpdateError::NoMatchingAsset => tr!("appimage-update-error-no-asset"),
        UpdateError::InvalidAppImage => tr!("appimage-update-error-invalid-file"),
        UpdateError::WrongArchitecture => tr!("appimage-update-error-wrong-arch"),
        UpdateError::ChecksumMismatch => tr!("appimage-update-error-checksum"),
        UpdateError::Io(detail) => tr!("appimage-update-error-io", detail = detail.as_str()),
    }
}
