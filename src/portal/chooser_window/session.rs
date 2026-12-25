//! Chooser session construction, path validation, filtering, and accept resolution.

use super::CHOOSER_HANDOVER;
use super::ChooserSession;
use super::Message;
use super::Mode;
use crate::entry::FileEntry;
use crate::enums::SortKey;
use crate::location::Location;
use crate::portal::Kind;
use crate::portal::Request;
use crate::tr;
use ashpd::PortalError;
use ashpd::Uri;
use ashpd::WindowIdentifierType;
use ashpd::desktop::file_chooser::Choice;
use ashpd::desktop::file_chooser::FileFilter;
use ashpd::desktop::file_chooser::SelectedFiles;
use futures_channel::oneshot;
use meridian_desktop::exec::uri_of_path;
use meridian_toolkit::Modifiers;
use meridian_toolkit::Selection;
use meridian_toolkit::Sender;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::task::Poll;
use std::time::Instant;

pub(super) enum AcceptOutcome {
    Reply(ashpd::backend::Result<SelectedFiles>),
    Enter(Location),
    Stay,
}

fn open_accept_paths(
    s: &ChooserSession,
    chosen: &[FileEntry],
    multiple: bool,
    directory: bool,
) -> Result<Vec<PathBuf>, AcceptOutcome> {
    let mut list: Vec<PathBuf> = chosen
        .iter()
        .filter(|e| directory == e.is_dir)
        .map(|e| e.path.clone())
        .collect();
    if list.is_empty()
        && directory
        && let Some(dir) = s.location.as_path()
    {
        list.push(dir.to_path_buf());
    }
    if list.is_empty() {
        if let [only] = chosen
            && only.is_dir
        {
            return Err(AcceptOutcome::Enter(Location::Path(only.path.clone())));
        }
        return Err(AcceptOutcome::Stay);
    }
    if !multiple {
        list.truncate(1);
    }
    Ok(list)
}

fn build_selected_files(
    s: &ChooserSession,
    paths: Vec<PathBuf>,
) -> ashpd::backend::Result<SelectedFiles> {
    let mut sel = SelectedFiles::default();
    for p in paths {
        let raw = uri_of_path(&p);
        let uri = Uri::parse(&raw)
            .map_err(|err| PortalError::Failed(format!("invalid file URI {raw}: {err}")))?;
        sel = sel.uri(uri);
    }
    for (k, v) in &s.choice_values {
        sel = sel.choice(k, v);
    }
    if let Some(f) = s.filters.get(s.active_filter) {
        sel = sel.current_filter(Some(f.clone()));
    }
    Ok(sel)
}

fn check_save_overwrite(s: &mut ChooserSession, paths: &[PathBuf]) -> bool {
    // The application is given the right to write what is chosen: an
    // existing file is replaced only once the user says so, a folder
    // never.
    match taken(paths) {
        Err(()) => {
            s.error = Some(tr!("a-folder-with-this-name-already"));
            false
        }
        Ok(existing)
            if !existing.is_empty() && std::mem::take(&mut s.replace_agreed) != existing =>
        {
            s.replacing = Some(existing);
            false
        }
        Ok(_) => true,
    }
}

pub(super) fn resolve_accept_outcome(s: &mut ChooserSession) -> AcceptOutcome {
    if matches!(
        s.location,
        Location::Computer | Location::Network | Location::RemoteHost(_) | Location::Remote(_)
    ) {
        if let Some(only) = s
            .selection
            .chosen()
            .next()
            .filter(|_| s.selection.len() == 1)
            .and_then(|idx| s.visible_entries().get(idx).cloned())
            .and_then(|entry| entry.target_location())
        {
            return AcceptOutcome::Enter(only);
        }
        return AcceptOutcome::Stay;
    }
    let visible = s.visible_entries();
    let chosen: Vec<FileEntry> = s
        .selection
        .chosen()
        .filter_map(|i| visible.get(i).cloned())
        .collect();
    let paths = match &s.mode {
        Mode::Open {
            multiple,
            directory,
        } => match open_accept_paths(s, &chosen, *multiple, *directory) {
            Ok(paths) => paths,
            Err(outcome) => return outcome,
        },
        Mode::Save => {
            let name = s.save_name.trim();
            if !valid_single_name(name) {
                s.error = Some(tr!("enter-a-valid-file-name"));
                return AcceptOutcome::Stay;
            }
            let Some(dir) = s.location.as_path() else {
                return AcceptOutcome::Stay;
            };
            vec![dir.join(name)]
        }
        Mode::SaveFiles(names) => {
            let Some(dir) = s.location.as_path() else {
                return AcceptOutcome::Stay;
            };
            let list: Vec<PathBuf> = names
                .iter()
                .filter_map(|n| safe_save_file_name(n))
                .map(|n| dir.join(n))
                .collect();
            if list.is_empty() {
                s.error = Some(tr!("enter-a-valid-file-name"));
                return AcceptOutcome::Stay;
            }
            list
        }
    };
    if matches!(s.mode, Mode::Save | Mode::SaveFiles(_)) && !check_save_overwrite(s, &paths) {
        return AcceptOutcome::Stay;
    }
    AcceptOutcome::Reply(build_selected_files(s, paths))
}

impl ChooserSession {
    pub(super) fn selection_mut(&mut self) -> &mut Selection {
        Rc::make_mut(&mut self.selection)
    }

    pub(super) fn clear_selection(&mut self) {
        if !self.selection.is_empty() {
            Rc::make_mut(&mut self.selection).clear();
        }
    }

    pub(super) fn reset_for_navigation(&mut self) {
        self.clear_selection();
        self.pending_select.clear();
        self.selection_mode = false;
        self.cursor = None;
        self.band_base = None;
        self.preview = None;
        self.end_search();
    }

    /// Ends the search it shows, going back to the folder's files.
    pub(super) fn end_search(&mut self) {
        self.search_cancel.cancel();
        self.search_gen += 1;
        self.searching = false;
        self.search_results = None;
        self.search_open = false;
        self.search_text.clear();
        self.refresh_visible();
    }

    pub(super) fn search_query(&self) -> crate::search::SearchQuery {
        crate::search::SearchQuery {
            text: self.search_text.clone(),
            show_hidden: self.show_hidden,
            recursive: crate::prefs::recursive_search_for(&self.location),
            ..crate::search::SearchQuery::default()
        }
    }

    /// Whether a search is typed and the files it finds are shown.
    pub(super) fn searched(&self) -> bool {
        self.search_open && !self.search_text.trim().is_empty()
    }

    pub(super) fn selected_paths(&self) -> Vec<PathBuf> {
        let visible = self.visible_entries();
        self.selection
            .chosen()
            .filter_map(|i| visible.get(i).map(|e| e.path.clone()))
            .collect()
    }

    pub(super) fn select_paths(&mut self, paths: &[PathBuf]) {
        let indices: Vec<usize> = self
            .visible
            .iter()
            .enumerate()
            .filter(|(_, e)| paths.contains(&e.path))
            .map(|(i, _)| i)
            .collect();
        self.clear_selection();
        if let Some(&first) = indices.first() {
            self.selection_mut().press(first, Modifiers::default());
            if indices.len() > 1 {
                self.selection_mut().band(indices, Modifiers::default());
            }
        }
        if let Some(cursor) = &self.cursor
            && !self.visible.iter().any(|e| &e.path == cursor)
        {
            self.cursor = None;
        }
    }

    pub(super) fn refresh_visible(&mut self) {
        let dir_only = matches!(
            self.mode,
            Mode::Open {
                directory: true,
                ..
            }
        );
        let filter = self.filters.get(self.active_filter);
        let source = self.search_results.as_ref().unwrap_or(&self.entries);
        let passthrough = !dir_only
            && filter
                .is_none_or(|f| f.pattern_filters().is_empty() && f.mimetype_filters().is_empty());
        if passthrough {
            self.visible = Rc::clone(source);
            return;
        }
        let filtered: Vec<FileEntry> = source
            .iter()
            .filter(|e| {
                if dir_only && !e.is_dir {
                    return false;
                }
                if let Some(f) = filter
                    && !e.is_dir
                    && !filter_matches(f, e)
                {
                    return false;
                }
                true
            })
            .cloned()
            .collect();
        self.visible = Rc::new(filtered);
    }

    pub(super) fn visible_entries(&self) -> &[FileEntry] {
        self.visible.as_slice()
    }

    pub(super) fn visible_entries_rc(&self) -> Rc<Vec<FileEntry>> {
        Rc::clone(&self.visible)
    }
}

/// Whether `entry` is one `filter` lets through: by a pattern of its
/// name, or its type being one of the filter's or a kind of one.
pub(super) fn filter_matches(filter: &FileFilter, entry: &FileEntry) -> bool {
    let patterns = filter.pattern_filters();
    let types = filter.mimetype_filters();
    if patterns.is_empty() && types.is_empty() {
        return true;
    }
    if patterns
        .iter()
        .any(|pattern| crate::glob::matches(pattern, &entry.display_name))
    {
        return true;
    }
    let mime = crate::entry::mime_db();
    types.iter().any(|kind| mime.is_a(&entry.mime_type, kind))
}

pub(super) fn watch_reply_cancellation(
    id: u64,
    reply_slot: Arc<Mutex<Option<oneshot::Sender<ashpd::backend::Result<SelectedFiles>>>>>,
    sender: Sender<Message>,
) -> meridian_loop::Task {
    meridian_loop::Task::start(async move {
        futures_util::future::poll_fn(|cx| {
            let mut guard = reply_slot.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.as_mut() {
                Some(tx) => tx.poll_canceled(cx),
                None => Poll::Ready(()),
            }
        })
        .await;
        let still_open = reply_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some();
        if still_open {
            sender.send(Message::Cancel(id));
        }
    })
}

fn valid_single_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\0')
}

fn safe_portal_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() || path.as_os_str().as_encoded_bytes().contains(&0) {
        return None;
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    Some(path.to_path_buf())
}

fn safe_save_file_name(path: &Path) -> Option<OsString> {
    let mut components = path.components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(name)), None)
            if !name.is_empty() && !name.as_encoded_bytes().contains(&0) =>
        {
            Some(name.to_os_string())
        }
        _ => None,
    }
}

pub(super) fn unescape_mnemonic(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            if chars.peek() == Some(&'_') {
                chars.next();
                out.push('_');
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[expect(
    clippy::too_many_arguments,
    reason = "async directory loader parameters"
)]
pub(super) fn spawn_path_loader(
    sender: Sender<Message>,
    id: u64,
    generation: u64,
    dir: PathBuf,
    show_hidden: bool,
    sort: SortKey,
    rev: bool,
    folders_first: bool,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    let read_tags = crate::prefs::use_tags();
    let count_items = crate::prefs::counts_for(&Location::Path(dir.clone()));
    meridian_loop::Task::start(async move {
        let (found, arrived) = async_channel::bounded::<Vec<FileEntry>>(4);
        let read = blocking::unblock(move || {
            let mut held = Vec::new();
            let mut handed = Instant::now();
            let _ = crate::folder::read_directory(
                &dir,
                show_hidden,
                read_tags,
                count_items,
                &cancel,
                |batch| {
                    held.extend(batch);
                    if handed.elapsed() >= CHOOSER_HANDOVER {
                        let mut chunk = std::mem::take(&mut held);
                        crate::sort::sort_entries(&mut chunk, sort, rev, folders_first);
                        let _ = found.send_blocking(chunk);
                        handed = Instant::now();
                    }
                },
            );
            crate::sort::sort_entries(&mut held, sort, rev, folders_first);
            held
        });
        while let Ok(chunk) = arrived.recv().await {
            sender.send(Message::FolderChunk(id, generation, chunk, false));
        }
        let rest = read.await;
        sender.send(Message::FolderChunk(id, generation, rest, true));
    })
    .detach();
}

struct RequestParts {
    mode: Mode,
    accept_label: Option<String>,
    modal: bool,
    filters: Vec<FileFilter>,
    current_filter: Option<FileFilter>,
    choices: Vec<Choice>,
    start: Option<PathBuf>,
    save_name: String,
}

fn unpack_request_kind(kind: Kind) -> RequestParts {
    match kind {
        Kind::Open(o) => RequestParts {
            mode: Mode::Open {
                multiple: o.multiple().unwrap_or(false),
                directory: o.directory().unwrap_or(false),
            },
            accept_label: o.accept_label().map(str::to_owned),
            modal: o.modal().unwrap_or(true),
            filters: o.filters().to_vec(),
            current_filter: o.current_filter().cloned(),
            choices: o.choices().to_vec(),
            start: o
                .current_folder()
                .and_then(|p| safe_portal_path(p.as_ref())),
            save_name: String::new(),
        },
        Kind::Save(o) => {
            let safe_file = o.current_file().and_then(|f| safe_portal_path(f.as_ref()));
            let start = safe_file
                .as_deref()
                .and_then(|f| f.parent().map(Path::to_path_buf))
                .or_else(|| {
                    o.current_folder()
                        .and_then(|p| safe_portal_path(p.as_ref()))
                });
            let save_name = o
                .current_name()
                .filter(|n| valid_single_name(n))
                .map(str::to_owned)
                .or_else(|| {
                    safe_file
                        .as_deref()
                        .and_then(|f| f.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .filter(|n| valid_single_name(n))
                })
                .unwrap_or_default();
            RequestParts {
                mode: Mode::Save,
                accept_label: o.accept_label().map(str::to_owned),
                modal: o.modal().unwrap_or(true),
                filters: o.filters().to_vec(),
                current_filter: o.current_filter().cloned(),
                choices: o.choices().to_vec(),
                start,
                save_name,
            }
        }
        Kind::SaveFiles(o) => RequestParts {
            mode: Mode::SaveFiles(
                o.files()
                    .iter()
                    .filter_map(|f| safe_save_file_name(f.as_ref()).map(PathBuf::from))
                    .collect(),
            ),
            accept_label: o.accept_label().map(str::to_owned),
            modal: o.modal().unwrap_or(true),
            filters: Vec::new(),
            current_filter: None,
            choices: o.choices().to_vec(),
            start: o
                .current_folder()
                .and_then(|p| safe_portal_path(p.as_ref())),
            save_name: String::new(),
        },
    }
}

fn initial_choice_values(choices: &[Choice]) -> HashMap<String, String> {
    let mut choice_values = HashMap::new();
    for c in choices {
        let initial = c.initial_selection();
        let value = if c.pairs().is_empty() {
            if initial == "true" { "true" } else { "false" }.to_owned()
        } else if c.pairs().iter().any(|(k, _)| *k == initial) {
            initial.to_owned()
        } else {
            c.pairs()
                .first()
                .map(|(k, _)| (*k).to_owned())
                .unwrap_or_default()
        };
        choice_values.insert(c.id().to_owned(), value);
    }
    choice_values
}

fn resolve_filters(filters: &mut Vec<FileFilter>, current_filter: Option<&FileFilter>) -> usize {
    if let Some(cur) = current_filter
        && !filters.contains(cur)
    {
        filters.push(cur.clone());
    }
    current_filter
        .and_then(|cur| filters.iter().position(|f| f == cur))
        .unwrap_or(0)
}

fn resolve_accept_label(accept_label: Option<String>, mode: &Mode) -> String {
    accept_label
        .map(|s| unescape_mnemonic(&s))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| match mode {
            Mode::Open {
                directory: true, ..
            } => tr!("choose"),
            Mode::Open { .. } => tr!("open"),
            Mode::Save | Mode::SaveFiles(_) => tr!("save"),
        })
}

pub(super) fn build_session(id: u64, req: Request) -> ChooserSession {
    let vp = crate::prefs::views();
    let parent = req.parent.as_ref().and_then(|p| match p {
        WindowIdentifierType::Wayland(handle) => Some(handle.clone()),
        WindowIdentifierType::X11(_) => None,
    });
    let RequestParts {
        mode,
        accept_label,
        modal,
        mut filters,
        current_filter,
        choices,
        start,
        save_name,
    } = unpack_request_kind(req.kind);

    let active_filter = resolve_filters(&mut filters, current_filter.as_ref());
    let start_dir = start
        .filter(|p| p.is_dir())
        .unwrap_or_else(meridian_dirs::home);
    let start_loc = Location::Path(start_dir);
    let choice_values = initial_choice_values(&choices);
    let accept = resolve_accept_label(accept_label, &mode);

    ChooserSession {
        id,
        title: if req.title.is_empty() {
            accept.clone()
        } else {
            req.title
        },
        parent,
        modal,
        mode,
        accept_label: accept,
        filters,
        active_filter,
        choices,
        choice_values,
        history: vec![start_loc.clone()],
        history_pos: 0,
        location: start_loc,
        entries: Rc::new(Vec::new()),
        visible: Rc::new(Vec::new()),
        selection: Rc::new(Selection::default()),
        selection_mode: false,
        cursor: None,
        stepped: 0,
        band_base: None,
        view_mode: vp.chooser_view_mode,
        sort_key: vp.chooser_sort_key,
        sort_reversed: vp.chooser_sort_reversed,
        show_hidden: vp.show_hidden,
        search_open: false,
        search_text: String::new(),
        search_results: None,
        searching: false,
        search_cancel: crate::search::CancelGuard::new(),
        search_gen: 0,
        save_name,
        error: None,
        window_size: None,
        narrow: false,
        edit_left_out: false,
        location_input: None,
        location_completion: None,
        grid_zoom: vp.chooser_grid_zoom,
        list_zoom: vp.chooser_list_zoom,
        new_folder: None,
        replacing: None,
        replace_agreed: Vec::new(),
        select_after: None,
        pending_select: Vec::new(),
        preview: None,
        preview_gen: 0,
        load_gen: 0,
        load_cancel: crate::search::CancelGuard::new(),
        load_listed: false,
        load_sort: (
            vp.chooser_sort_key,
            vp.chooser_sort_reversed,
            crate::prefs::folders_first(),
        ),
        thumb_gen: 0,
        connect_server: None,
        vfs_prompt: None,
        unlock: None,
        last_click: None,
        reply: Arc::new(Mutex::new(Some(req.reply))),
        cancel_watch: None,
    }
}

impl ChooserSession {
    pub(super) fn footer_stacked(&self) -> bool {
        self.narrow || self.window_size.is_some_and(|(w, _)| w < 760.0)
    }

    pub(super) fn computer_compact(&self) -> bool {
        self.window_size
            .map(|(w, _)| if self.narrow { w } else { (w - 220.0).max(0.0) })
            .is_some_and(|w| w < crate::ui::views::computer::COMPUTER_GRID_MIN_WIDTH)
    }
}

/// The files of `paths` that are there already, which saving replaces; an error when one
/// of them is a folder, which cannot be saved over.
pub(super) fn taken(paths: &[PathBuf]) -> Result<Vec<PathBuf>, ()> {
    let mut existing = Vec::new();
    for path in paths {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() || path.is_dir() => return Err(()),
            Ok(_) => existing.push(path.clone()),
            Err(_) => {}
        }
    }
    Ok(existing)
}
