use std::{
    collections::HashSet,
    fs,
    ops::Range,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::{self, Sender},
    thread,
    time::{Duration, Instant},
};

use anyhow::Context;
use chrono::Local;
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use percent_encoding::percent_decode_str;
use ratatui::layout::Rect;
use regex::RegexBuilder;
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    clipboard::Clipboard,
    config::{self, Config, NoteFolder, NoteSort},
    error::NoteReadError,
    event::{Event, Events, ScanResult},
    external_editor,
    markdown::{NoteLink, NoteLinkTarget},
    notes::{model::Note, naming, scan},
    terminal::TerminalGuard,
    theme::Theme,
    ui,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Pane {
    Folders,
    Notes,
    Viewer,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FolderFilter {
    AllNotes,
    Directory(PathBuf),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FolderEntry {
    NoteFolder(usize),
    AllNotes,
    Directory(PathBuf),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FolderRow {
    pub entry: FolderEntry,
    pub depth: usize,
    pub has_children: bool,
    pub expanded: bool,
}

pub enum NewFolderTarget {
    Subfolder(PathBuf),
    NoteRoot,
}

pub struct NewFolderPrompt {
    pub target: NewFolderTarget,
    pub input: String,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextCell {
    pub column: u16,
    pub row: u16,
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MouseSelectionTarget {
    Viewer,
    Editor,
}

/// Maximum number of undo steps kept for the loaded note.
const UNDO_LIMIT: usize = 200;

#[derive(Clone, Debug, Eq, PartialEq)]
struct EditSnapshot {
    content: String,
    cursor: usize,
    selection_anchor: Option<usize>,
}

/// Consecutive edits of a compatible group are undone together.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EditGroup {
    Word,
    Space,
    Deletion,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct NoteHistoryEntry {
    path: PathBuf,
    editor_cursor: usize,
    editor_scroll: u16,
    editor_horizontal_scroll: u16,
    viewer_scroll: u16,
}

pub struct App {
    pub note_folders: Vec<NoteFolder>,
    pub selected_folder_row: usize,
    pub active_folder: usize,
    pub subfolders: Vec<PathBuf>,
    pub folder_filter: FolderFilter,
    pub note_sort: NoteSort,
    pub ignored_subfolder_patterns: Vec<String>,
    pub theme: Theme,
    pub all_notes: Vec<Note>,
    pub notes: Vec<Note>,
    pub selected_note: usize,
    pub pane: Pane,
    pub content: String,
    pub current_note: Option<PathBuf>,
    pub editing: bool,
    pub editor_cursor: usize,
    pub editor_selection_anchor: Option<usize>,
    pub editor_scroll: u16,
    pub editor_horizontal_scroll: u16,
    pub editor_page_size: u16,
    pub viewer_scroll: u16,
    pub viewer_cursor: usize,
    pub viewer_selection_anchor: Option<usize>,
    pub viewer_follow_selection: bool,
    pub viewer_max_scroll: u16,
    pub viewer_page_size: u16,
    pub viewer_heading: Option<String>,
    pub status: String,
    pub loading: bool,
    pub search_query: String,
    pub searching: bool,
    pub note_search_query: String,
    pub note_searching: bool,
    pub note_search_match: Option<Range<usize>>,
    pub note_search_match_index: usize,
    pub note_search_match_count: usize,
    pub show_help: bool,
    pub show_settings: bool,
    pub confirm_delete: bool,
    pub new_folder: Option<NewFolderPrompt>,
    pub settings_interval: String,
    pub folder_area: Rect,
    pub notes_area: Rect,
    pub viewer_area: Rect,
    pub viewer_links: Vec<NoteLink>,
    pub viewer_link_cells: Vec<(u16, u16, usize)>,
    pub viewer_text_cells: Vec<TextCell>,
    pub editor_text_cells: Vec<TextCell>,
    pub folder_list_offset: usize,
    pub note_list_offset: usize,
    note_history: Vec<NoteHistoryEntry>,
    note_history_index: Option<usize>,
    remembered_note: Option<PathBuf>,
    undo_stack: Vec<EditSnapshot>,
    redo_stack: Vec<EditSnapshot>,
    edit_group: Option<EditGroup>,
    edit_generation: u64,
    persisted_content: String,
    dirty: bool,
    dirty_since: Option<Instant>,
    external_conflict: bool,
    save_interval: Duration,
    should_quit: bool,
    external_editor_requested: bool,
    clipboard: Clipboard,
    mouse_selection: Option<MouseSelectionTarget>,
    mouse_selection_origin: Option<(u16, u16)>,
    mouse_pending_link: Option<NoteLinkTarget>,
    expanded_subfolders: HashSet<PathBuf>,
    scan_generation: u64,
}

impl App {
    fn new(config: Config) -> Self {
        let mut expanded_subfolders = HashSet::new();
        expanded_subfolders.insert(PathBuf::new());
        Self {
            selected_folder_row: config.active_folder,
            active_folder: config.active_folder,
            subfolders: Vec::new(),
            folder_filter: FolderFilter::AllNotes,
            note_sort: config.note_sort,
            ignored_subfolder_patterns: config.ignored_subfolder_patterns,
            theme: config.theme,
            note_folders: config.note_folders,
            all_notes: Vec::new(),
            notes: Vec::new(),
            selected_note: 0,
            pane: Pane::Notes,
            content: String::new(),
            current_note: None,
            editing: false,
            editor_cursor: 0,
            editor_selection_anchor: None,
            editor_scroll: 0,
            editor_horizontal_scroll: 0,
            editor_page_size: 1,
            viewer_scroll: 0,
            viewer_cursor: 0,
            viewer_selection_anchor: None,
            viewer_follow_selection: false,
            viewer_max_scroll: 0,
            viewer_page_size: 1,
            viewer_heading: None,
            status: "Scanning notes...".into(),
            loading: true,
            search_query: String::new(),
            searching: false,
            note_search_query: String::new(),
            note_searching: false,
            note_search_match: None,
            note_search_match_index: 0,
            note_search_match_count: 0,
            show_help: false,
            show_settings: false,
            confirm_delete: false,
            new_folder: None,
            settings_interval: config.save_interval_seconds.to_string(),
            folder_area: Rect::default(),
            notes_area: Rect::default(),
            viewer_area: Rect::default(),
            viewer_links: Vec::new(),
            viewer_link_cells: Vec::new(),
            viewer_text_cells: Vec::new(),
            editor_text_cells: Vec::new(),
            folder_list_offset: 0,
            note_list_offset: 0,
            note_history: Vec::new(),
            note_history_index: None,
            remembered_note: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            edit_group: None,
            edit_generation: 0,
            persisted_content: String::new(),
            dirty: false,
            dirty_since: None,
            external_conflict: false,
            save_interval: Duration::from_secs(config.save_interval_seconds.max(1)),
            should_quit: false,
            external_editor_requested: false,
            clipboard: Clipboard::new(),
            mouse_selection: None,
            mouse_selection_origin: None,
            mouse_pending_link: None,
            expanded_subfolders,
            scan_generation: 0,
        }
    }

    pub fn root(&self) -> &Path {
        &self.note_folders[self.active_folder].path
    }

    pub fn uses_subfolders(&self) -> bool {
        self.note_folders[self.active_folder].show_subfolders
    }

    pub fn folder_rows(&self) -> Vec<FolderRow> {
        let mut rows = Vec::new();
        for index in 0..self.note_folders.len() {
            let active = index == self.active_folder;
            rows.push(FolderRow {
                entry: FolderEntry::NoteFolder(index),
                depth: 0,
                has_children: false,
                expanded: false,
            });
            if !active || !self.uses_subfolders() {
                continue;
            }
            rows.push(FolderRow {
                entry: FolderEntry::AllNotes,
                depth: 1,
                has_children: false,
                expanded: false,
            });
            let root = PathBuf::new();
            rows.push(FolderRow {
                entry: FolderEntry::Directory(root.clone()),
                depth: 1,
                has_children: self.directory_has_children(&root),
                expanded: self.expanded_subfolders.contains(&root),
            });
            rows.extend(
                self.subfolders
                    .iter()
                    .filter(|path| self.subfolder_is_visible(path))
                    .map(|path| FolderRow {
                        entry: FolderEntry::Directory(path.clone()),
                        depth: path.components().count() + 1,
                        has_children: self.directory_has_children(path),
                        expanded: self.expanded_subfolders.contains(path),
                    }),
            );
        }
        rows
    }

    pub fn note_label(&self, note: &Note) -> String {
        if self.folder_filter == FolderFilter::AllNotes {
            note.relative_path.with_extension("").display().to_string()
        } else {
            note.name()
        }
    }

    fn directory_has_children(&self, directory: &Path) -> bool {
        self.subfolders
            .iter()
            .any(|path| path.parent() == Some(directory))
    }

    fn subfolder_is_visible(&self, path: &Path) -> bool {
        let mut parent = path.parent();
        while let Some(directory) = parent {
            if !self.expanded_subfolders.contains(directory) {
                return false;
            }
            if directory.as_os_str().is_empty() {
                break;
            }
            parent = directory.parent();
        }
        true
    }

    fn scan_finished(&mut self, folder: usize, result: Result<scan::NoteInventory, String>) {
        if folder != self.active_folder {
            return;
        }
        self.loading = false;
        match result {
            Ok(mut inventory) => {
                let selected_entry = self
                    .folder_rows()
                    .get(self.selected_folder_row)
                    .map(|row| row.entry.clone());
                sort_notes(&mut inventory.notes, self.note_sort);
                if !self.uses_subfolders() {
                    inventory
                        .notes
                        .retain(|note| note.relative_path.parent() == Some(Path::new("")));
                    inventory.subfolders.clear();
                    self.folder_filter = FolderFilter::AllNotes;
                }
                self.all_notes = inventory.notes;
                self.subfolders = inventory.subfolders;
                if let FolderFilter::Directory(path) = &self.folder_filter
                    && !path.as_os_str().is_empty()
                    && !self.subfolders.contains(path)
                {
                    self.folder_filter = FolderFilter::AllNotes;
                }
                self.apply_search();
                let fallback = match &self.folder_filter {
                    FolderFilter::AllNotes => FolderEntry::AllNotes,
                    FolderFilter::Directory(path) => FolderEntry::Directory(path.clone()),
                };
                self.selected_folder_row = selected_entry
                    .and_then(|entry| self.folder_rows().iter().position(|row| row.entry == entry))
                    .or_else(|| {
                        self.folder_rows()
                            .iter()
                            .position(|row| row.entry == fallback)
                    })
                    .unwrap_or(folder);
                if self.search_query.is_empty() {
                    self.status = format!(
                        "{} / {}: {} notes",
                        self.note_folders[folder].name,
                        self.folder_filter_label(),
                        self.notes.len()
                    );
                }
            }
            Err(error) => self.status = error,
        }
    }

    fn scan_event_finished(
        &mut self,
        folder: usize,
        generation: u64,
        result: Result<scan::NoteInventory, String>,
    ) {
        if generation == self.scan_generation {
            self.scan_finished(folder, result);
        }
    }

    fn handle_key(&mut self, key: KeyEvent, scans: &Sender<ScanResult>) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        let group = self.edit_group_for(key);
        self.record_edit(group, |app| app.handle_key_press(key, scans));
    }

    fn edit_group_for(&self, key: KeyEvent) -> Option<EditGroup> {
        if !self.editing || self.editor_selection().is_some() {
            return None;
        }
        match key.code {
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                Some(if character.is_whitespace() {
                    EditGroup::Space
                } else {
                    EditGroup::Word
                })
            }
            KeyCode::Backspace | KeyCode::Delete if key.modifiers.is_empty() => {
                Some(EditGroup::Deletion)
            }
            _ => None,
        }
    }

    /// Runs an action and records the previous note state as an undo step if
    /// the action changed the note content.
    fn record_edit(&mut self, group: Option<EditGroup>, action: impl FnOnce(&mut Self)) -> bool {
        let generation = self.edit_generation;
        let before = self.edit_snapshot();
        action(self);
        // Undo, redo, and note reloads manage the history themselves.
        if self.edit_generation != generation || self.content == before.content {
            self.edit_group = None;
            return false;
        }
        let continues = matches!(
            (self.edit_group, group),
            (Some(EditGroup::Word), Some(EditGroup::Word))
                | (
                    Some(EditGroup::Space),
                    Some(EditGroup::Space | EditGroup::Word)
                )
                | (Some(EditGroup::Deletion), Some(EditGroup::Deletion))
        );
        if !continues {
            self.undo_stack.push(before);
            if self.undo_stack.len() > UNDO_LIMIT {
                self.undo_stack.remove(0);
            }
        }
        self.redo_stack.clear();
        self.edit_group = group;
        true
    }

    fn edit_snapshot(&self) -> EditSnapshot {
        EditSnapshot {
            content: self.content.clone(),
            cursor: self.editor_cursor,
            selection_anchor: self.editor_selection_anchor,
        }
    }

    fn reset_edit_history(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.edit_group = None;
        self.edit_generation += 1;
    }

    fn undo_edit(&mut self, redo: bool) {
        let snapshot = if redo {
            self.redo_stack.pop()
        } else {
            self.undo_stack.pop()
        };
        let Some(snapshot) = snapshot else {
            self.status = if redo {
                "Nothing to redo"
            } else {
                "Nothing to undo"
            }
            .into();
            return;
        };
        let current = self.edit_snapshot();
        if redo {
            self.undo_stack.push(current);
        } else {
            self.redo_stack.push(current);
        }
        self.content = snapshot.content;
        self.editor_cursor = snapshot.cursor;
        self.editor_selection_anchor = snapshot.selection_anchor;
        self.edit_group = None;
        self.edit_generation += 1;
        self.mark_dirty();
        self.status = if redo { "Redo" } else { "Undo" }.into();
    }

    fn handle_key_press(&mut self, key: KeyEvent, scans: &Sender<ScanResult>) {
        if self.show_help {
            self.show_help = false;
            return;
        }
        if self.show_settings {
            self.handle_settings_key(key);
            return;
        }
        if self.confirm_delete {
            match key.code {
                KeyCode::Char('y') | KeyCode::Enter => self.delete_current_note(),
                KeyCode::Char('n') | KeyCode::Esc => {
                    self.confirm_delete = false;
                    self.status = "Note deletion cancelled".into();
                }
                _ => {}
            }
            return;
        }
        if self.new_folder.is_some() {
            self.handle_new_folder_key(key, scans);
            return;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.copy_selection();
            return;
        }
        if key.modifiers == KeyModifiers::ALT {
            match key.code {
                KeyCode::Left => {
                    self.navigate_note_history(-1);
                    return;
                }
                KeyCode::Right => {
                    self.navigate_note_history(1);
                    return;
                }
                _ => {}
            }
        }
        if self.note_searching {
            self.handle_note_search_key(key);
            return;
        }
        if key.code == KeyCode::Char('e') && key.modifiers == KeyModifiers::CONTROL {
            self.external_editor_requested = self.current_note.is_some();
            return;
        }
        let starts_search = (key.code == KeyCode::Char('/') && !self.editing)
            || (key.code == KeyCode::Char('f') && key.modifiers.contains(KeyModifiers::CONTROL));
        if starts_search
            && (self.editing || self.pane == Pane::Viewer)
            && self.current_note.is_some()
        {
            self.start_note_search();
            return;
        }
        if key.code == KeyCode::F(3) && !self.note_search_query.is_empty() {
            let direction = if key.modifiers.contains(KeyModifiers::SHIFT) {
                -1
            } else {
                1
            };
            self.move_note_search_match(direction);
            return;
        }
        if self.editing {
            self.handle_editor_key(key);
            return;
        }
        if self.searching {
            self.handle_search_key(key);
            return;
        }
        if self.pane == Pane::Viewer && key.modifiers.contains(KeyModifiers::SHIFT) {
            match key.code {
                KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down => {
                    self.extend_viewer_selection(
                        key.code,
                        key.modifiers.contains(KeyModifiers::CONTROL),
                    );
                    return;
                }
                _ => {}
            }
        }
        if self.pane == Pane::Viewer
            && self.current_note.is_some()
            && key.code == KeyCode::Char(' ')
            && key.modifiers == KeyModifiers::CONTROL
        {
            self.activate_viewer_position();
            return;
        }
        if self.pane == Pane::Viewer {
            match key.code {
                KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down => {
                    self.move_viewer_cursor(
                        key.code,
                        key.modifiers.contains(KeyModifiers::CONTROL),
                    );
                    return;
                }
                _ => {}
            }
        }
        if self.pane == Pane::Folders {
            match key.code {
                KeyCode::Left => {
                    self.close_or_select_parent_folder();
                    return;
                }
                KeyCode::Right => {
                    self.expand_selected_folder();
                    return;
                }
                _ => {}
            }
        }
        match key.code {
            KeyCode::Char('q') => {
                self.save_note();
                self.should_quit = true;
            }
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char('s') => self.show_settings = true,
            KeyCode::Char('n') if key.modifiers == KeyModifiers::ALT => {
                self.prompt_for_folder(NewFolderTarget::NoteRoot);
            }
            KeyCode::Char('N')
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.prompt_for_subfolder();
            }
            KeyCode::Char('n') => self.create_note(),
            KeyCode::Char('d') if self.current_note.is_some() => self.confirm_delete = true,
            KeyCode::Char('/') => {
                self.searching = true;
                self.pane = Pane::Notes;
                self.update_search_status();
            }
            KeyCode::Char('f') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.searching = true;
                self.pane = Pane::Notes;
                self.update_search_status();
            }
            KeyCode::Esc if !self.note_search_query.is_empty() && self.search_query.is_empty() => {
                self.clear_note_search();
            }
            KeyCode::Esc if !self.search_query.is_empty() => {
                self.search_query.clear();
                self.apply_search();
            }
            KeyCode::Esc if self.pane == Pane::Viewer => {
                self.viewer_selection_anchor = None;
                self.viewer_follow_selection = false;
                self.pane = Pane::Notes;
            }
            KeyCode::Char('e')
                if matches!(self.pane, Pane::Notes | Pane::Viewer)
                    && self.current_note.is_some() =>
            {
                self.start_editing();
            }
            KeyCode::Char('E') if matches!(self.pane, Pane::Notes | Pane::Viewer) => {
                self.external_editor_requested = self.current_note.is_some();
            }
            KeyCode::Char('j') | KeyCode::Down => self.move_selection(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_selection(-1),
            KeyCode::PageDown => self.move_viewer_page(1),
            KeyCode::PageUp => self.move_viewer_page(-1),
            KeyCode::Home if self.pane == Pane::Viewer => {
                self.viewer_cursor = 0;
                self.viewer_selection_anchor = None;
                self.viewer_follow_selection = true;
                self.viewer_scroll = 0;
            }
            KeyCode::End if self.pane == Pane::Viewer => {
                self.viewer_cursor = self.content.len();
                self.viewer_selection_anchor = None;
                self.viewer_follow_selection = true;
                self.viewer_scroll = self.viewer_max_scroll;
            }
            KeyCode::Char('h') | KeyCode::Left | KeyCode::BackTab => self.previous_pane(),
            KeyCode::Char('l') | KeyCode::Right | KeyCode::Tab => self.next_pane(),
            KeyCode::Enter => self.open_selection(scans),
            KeyCode::Char('R') => self.start_scan(scans),
            _ => {}
        }
    }

    fn handle_search_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.searching = false;
                self.search_query.clear();
                self.apply_search();
            }
            KeyCode::Enter => {
                self.searching = false;
                self.update_search_status();
            }
            KeyCode::Backspace => {
                self.search_query.pop();
                self.apply_search();
            }
            KeyCode::Down => self.move_selection(1),
            KeyCode::Up => self.move_selection(-1),
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.search_query.push(character);
                self.apply_search();
            }
            _ => {}
        }
    }

    fn start_note_search(&mut self) {
        if self.note_search_query.is_empty() && !self.search_query.is_empty() {
            self.note_search_query.clone_from(&self.search_query);
            self.update_note_search();
        }
        self.note_searching = true;
        self.update_note_search_status();
    }

    fn handle_note_search_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.clear_note_search(),
            KeyCode::Enter => {
                self.note_searching = false;
                self.update_note_search_status();
            }
            KeyCode::F(3) => {
                let direction = if key.modifiers.contains(KeyModifiers::SHIFT) {
                    -1
                } else {
                    1
                };
                self.move_note_search_match(direction);
            }
            KeyCode::Backspace => {
                self.note_search_query.pop();
                self.update_note_search();
            }
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.note_search_query.push(character);
                self.update_note_search();
            }
            _ => {}
        }
    }

    fn update_note_search(&mut self) {
        let matches = note_search_matches(&self.content, &self.note_search_query);
        self.note_search_match_count = matches.len();
        self.note_search_match_index = 0;
        self.note_search_match = matches.first().cloned();
        self.reveal_note_search_match();
        self.update_note_search_status();
    }

    fn move_note_search_match(&mut self, direction: isize) {
        let matches = note_search_matches(&self.content, &self.note_search_query);
        if matches.is_empty() {
            self.note_search_match = None;
            self.note_search_match_index = 0;
            self.note_search_match_count = 0;
            self.update_note_search_status();
            return;
        }
        let current = self
            .note_search_match
            .as_ref()
            .and_then(|active| matches.iter().position(|range| range == active))
            .unwrap_or(0);
        self.note_search_match_index = if direction < 0 {
            current.checked_sub(1).unwrap_or(matches.len() - 1)
        } else {
            (current + 1) % matches.len()
        };
        self.note_search_match_count = matches.len();
        self.note_search_match = Some(matches[self.note_search_match_index].clone());
        self.reveal_note_search_match();
        self.update_note_search_status();
    }

    fn reveal_note_search_match(&mut self) {
        let Some(range) = &self.note_search_match else {
            return;
        };
        if self.editing {
            self.editor_cursor = range.start;
            self.editor_selection_anchor = None;
        } else {
            self.viewer_cursor = range.start;
            self.viewer_selection_anchor = None;
            self.viewer_follow_selection = true;
        }
    }

    fn update_note_search_status(&mut self) {
        self.status = if self.note_search_query.is_empty() {
            "Find: ".into()
        } else if self.note_search_match_count == 0 {
            format!("Find: {} (no matches)", self.note_search_query)
        } else {
            format!(
                "Find: {} ({} of {})",
                self.note_search_query,
                self.note_search_match_index + 1,
                self.note_search_match_count
            )
        };
    }

    fn clear_note_search(&mut self) {
        self.note_search_query.clear();
        self.note_searching = false;
        self.note_search_match = None;
        self.note_search_match_index = 0;
        self.note_search_match_count = 0;
        self.status = self
            .current_note
            .as_ref()
            .map_or_else(String::new, |path| path.display().to_string());
    }

    fn sync_note_search_from_list(&mut self) {
        self.note_search_query.clone_from(&self.search_query);
        self.note_searching = false;
        if self.note_search_query.is_empty() {
            self.note_search_match = None;
            self.note_search_match_index = 0;
            self.note_search_match_count = 0;
        } else {
            self.update_note_search();
        }
    }

    fn apply_search(&mut self) {
        let selected_path = self
            .current_note
            .clone()
            .or_else(|| self.remembered_note.take());
        let terms = search_terms(&self.search_query);
        self.notes = self
            .all_notes
            .iter()
            .filter(|note| self.note_matches_folder(note))
            .filter(|note| terms.is_empty() || note.matches_search(&terms))
            .cloned()
            .collect();
        self.selected_note = selected_path
            .and_then(|path| {
                self.notes
                    .iter()
                    .position(|note| note.relative_path == path)
            })
            .unwrap_or(0);
        self.note_list_offset = 0;
        if self.notes.is_empty() {
            self.capture_note_position();
            self.content.clear();
            self.reset_note_state();
            self.persisted_content.clear();
            self.current_note = None;
            self.viewer_scroll = 0;
            self.sync_note_search_from_list();
        } else {
            self.load_selected_note();
        }
        self.update_search_status();
    }

    fn update_search_status(&mut self) {
        let folder = self.folder_filter_label();
        if self.search_query.is_empty() {
            self.status = format!("{folder}: {} notes", self.notes.len());
        } else {
            let folder_notes = self
                .all_notes
                .iter()
                .filter(|note| self.note_matches_folder(note))
                .count();
            self.status = format!(
                "Search: {} in {folder} ({} of {} notes)",
                self.search_query,
                self.notes.len(),
                folder_notes
            );
        }
    }

    fn note_matches_folder(&self, note: &Note) -> bool {
        match &self.folder_filter {
            FolderFilter::AllNotes => true,
            FolderFilter::Directory(directory) => note.relative_path.parent() == Some(directory),
        }
    }

    fn folder_filter_label(&self) -> String {
        match &self.folder_filter {
            FolderFilter::AllNotes => "All notes".into(),
            FolderFilter::Directory(path) if path.as_os_str().is_empty() => "/".into(),
            FolderFilter::Directory(path) => path.display().to_string(),
        }
    }

    fn handle_editor_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            // Terminals report Ctrl-Shift-Z as either `z` with Shift or `Z`.
            let redo = match key.code {
                KeyCode::Char('z') => Some(key.modifiers.contains(KeyModifiers::SHIFT)),
                KeyCode::Char('Z' | 'y') => Some(true),
                _ => None,
            };
            if let Some(redo) = redo {
                self.undo_edit(redo);
                return;
            }
        }
        if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.save_note();
            return;
        }
        if key.code == KeyCode::Char(' ') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.editor_selection_anchor = None;
            if let Some(target) = crate::markdown::note_links(&self.content)
                .into_iter()
                .find(|link| {
                    link.range.start <= self.editor_cursor && self.editor_cursor <= link.range.end
                })
                .map(|link| link.target)
            {
                self.open_note_link(&target);
                return;
            }
            self.toggle_checkbox_at(self.editor_cursor);
            return;
        }
        if key.code == KeyCode::Char('r') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.reload_note();
            return;
        }
        if matches!(key.code, KeyCode::Char('v' | 'V'))
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            if let Some(text) = self.clipboard.text() {
                if key.modifiers.contains(KeyModifiers::SHIFT) || key.code == KeyCode::Char('V') {
                    self.paste_editor_link(&text);
                } else {
                    self.insert_editor_text(&text);
                }
            }
            return;
        }
        if key.code == KeyCode::Char('x') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.cut_editor_selection();
            return;
        }
        if key.modifiers.contains(KeyModifiers::SHIFT)
            && matches!(
                key.code,
                KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down
            )
        {
            self.editor_selection_anchor
                .get_or_insert(self.editor_cursor);
            self.move_editor_cursor(key.code, key.modifiers.contains(KeyModifiers::CONTROL));
            return;
        }
        match key.code {
            KeyCode::Esc if self.editor_selection().is_some() => {
                self.editor_selection_anchor = None;
            }
            KeyCode::Esc => {
                self.save_note();
                if !self.dirty {
                    self.editing = false;
                    self.viewer_cursor = self.editor_cursor;
                    self.viewer_selection_anchor = None;
                    self.viewer_follow_selection = true;
                    self.status = self
                        .current_note
                        .as_ref()
                        .map_or_else(String::new, |path| path.display().to_string());
                }
            }
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                let mut encoded = [0; 4];
                self.insert_editor_text(character.encode_utf8(&mut encoded));
            }
            KeyCode::Enter => self.handle_editor_enter(),
            KeyCode::Tab => {
                self.handle_editor_indent(key.modifiers.contains(KeyModifiers::SHIFT));
            }
            KeyCode::BackTab => self.handle_editor_indent(true),
            KeyCode::Backspace if self.editor_selection().is_some() => {
                self.insert_editor_text("");
            }
            KeyCode::Backspace if key.modifiers.contains(KeyModifiers::ALT) => {
                self.delete_editor_line();
            }
            KeyCode::Backspace if self.editor_cursor > 0 => {
                let previous = if key.modifiers.contains(KeyModifiers::CONTROL) {
                    previous_word_boundary(&self.content, self.editor_cursor)
                } else {
                    previous_boundary(&self.content, self.editor_cursor)
                };
                self.content.drain(previous..self.editor_cursor);
                self.editor_cursor = previous;
                self.editor_selection_anchor = None;
                self.mark_dirty();
            }
            KeyCode::Delete if self.editor_selection().is_some() => {
                self.insert_editor_text("");
            }
            KeyCode::Delete if self.editor_cursor < self.content.len() => {
                let next = next_boundary(&self.content, self.editor_cursor);
                self.content.drain(self.editor_cursor..next);
                self.mark_dirty();
            }
            KeyCode::Left | KeyCode::Right => {
                self.editor_selection_anchor = None;
                self.move_editor_cursor(key.code, key.modifiers.contains(KeyModifiers::CONTROL));
            }
            KeyCode::Up => {
                self.editor_selection_anchor = None;
                self.move_editor_vertical(-1);
            }
            KeyCode::Down => {
                self.editor_selection_anchor = None;
                self.move_editor_vertical(1);
            }
            KeyCode::PageUp => {
                self.editor_selection_anchor = None;
                for _ in 0..self.editor_page_size {
                    self.move_editor_vertical(-1);
                }
            }
            KeyCode::PageDown => {
                self.editor_selection_anchor = None;
                for _ in 0..self.editor_page_size {
                    self.move_editor_vertical(1);
                }
            }
            KeyCode::Home if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.editor_selection_anchor = None;
                self.editor_cursor = 0;
            }
            KeyCode::End if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.editor_selection_anchor = None;
                self.editor_cursor = self.content.len();
            }
            KeyCode::Home => {
                self.editor_selection_anchor = None;
                self.editor_cursor = self.content[..self.editor_cursor]
                    .rfind('\n')
                    .map_or(0, |index| index + 1);
            }
            KeyCode::End => {
                self.editor_selection_anchor = None;
                self.editor_cursor += self.content[self.editor_cursor..]
                    .find('\n')
                    .unwrap_or(self.content.len() - self.editor_cursor);
            }
            _ => {}
        }
    }

    fn handle_settings_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.show_settings = false;
                self.settings_interval = self.save_interval.as_secs().to_string();
            }
            KeyCode::Enter => {
                let Some(value) = self
                    .settings_interval
                    .parse::<u64>()
                    .ok()
                    .filter(|value| *value > 0)
                else {
                    self.status = "Save interval must be at least 1 second".into();
                    return;
                };
                match config::save_interval_seconds(value) {
                    Ok(()) => {
                        self.save_interval = Duration::from_secs(value);
                        self.show_settings = false;
                        self.status = format!("Save interval set to {value} seconds");
                    }
                    Err(error) => self.status = format!("Unable to save settings: {error:#}"),
                }
            }
            KeyCode::Char(character) if character.is_ascii_digit() => {
                if self.settings_interval == "0" {
                    self.settings_interval.clear();
                }
                self.settings_interval.push(character);
            }
            KeyCode::Backspace => {
                self.settings_interval.pop();
            }
            KeyCode::Up => self.adjust_interval(1),
            KeyCode::Down => self.adjust_interval(-1),
            _ => {}
        }
    }

    fn adjust_interval(&mut self, delta: i64) {
        let current = self.settings_interval.parse::<u64>().unwrap_or(1);
        self.settings_interval = if delta > 0 {
            current.saturating_add(delta as u64)
        } else {
            current.saturating_sub(delta.unsigned_abs()).max(1)
        }
        .to_string();
    }

    fn mark_dirty(&mut self) {
        self.note_search_query.clear();
        self.note_searching = false;
        self.note_search_match = None;
        self.note_search_match_index = 0;
        self.note_search_match_count = 0;
        self.dirty = self.content != self.persisted_content;
        if self.dirty {
            self.dirty_since.get_or_insert_with(Instant::now);
            self.status = "Modified".into();
        } else {
            self.dirty_since = None;
        }
    }

    pub fn editor_selection(&self) -> Option<std::ops::Range<usize>> {
        selection_range(self.editor_selection_anchor, self.editor_cursor)
    }

    pub fn viewer_selection(&self) -> Option<std::ops::Range<usize>> {
        selection_range(self.viewer_selection_anchor, self.viewer_cursor)
    }

    fn copy_selection(&mut self) {
        let selection = if self.editing {
            self.editor_selection()
        } else if self.pane == Pane::Viewer {
            self.viewer_selection()
        } else {
            None
        };
        let Some(selection) = selection else {
            self.status = "No text selected".into();
            return;
        };
        let text = self.content[selection].to_owned();
        let system = self.clipboard.set_text(text.clone());
        self.status = if system {
            format!("Copied {} characters", text.chars().count())
        } else {
            format!(
                "Copied {} characters (system clipboard unavailable)",
                text.chars().count()
            )
        };
    }

    fn start_editing(&mut self) {
        if self.pane == Pane::Viewer {
            self.editor_cursor = self.viewer_cursor.min(self.content.len());
            while !self.content.is_char_boundary(self.editor_cursor) {
                self.editor_cursor -= 1;
            }
            self.editor_selection_anchor = self.viewer_selection_anchor;
            self.editor_scroll = self.viewer_scroll;
        }
        self.editing = true;
        self.status = "Editing note".into();
    }

    fn insert_editor_text(&mut self, text: &str) {
        let selection = self
            .editor_selection()
            .unwrap_or(self.editor_cursor..self.editor_cursor);
        let start = selection.start;
        self.content.replace_range(selection, text);
        self.editor_cursor = start + text.len();
        self.editor_selection_anchor = None;
        self.mark_dirty();
    }

    fn delete_editor_line(&mut self) {
        let line_start = self.content[..self.editor_cursor]
            .rfind('\n')
            .map_or(0, |index| index + 1);
        let (start, end) = self.content[self.editor_cursor..].find('\n').map_or_else(
            // The last line has no following separator, so remove the preceding one.
            || (line_start.saturating_sub(1), self.content.len()),
            |index| (line_start, self.editor_cursor + index + 1),
        );
        if start == end {
            return;
        }
        self.content.drain(start..end);
        self.editor_cursor = start;
        self.editor_selection_anchor = None;
        self.mark_dirty();
    }

    fn handle_paste(&mut self, text: &str) {
        if let Some(prompt) = &mut self.new_folder {
            prompt.paste(text);
        } else if self.editing {
            // Terminal paste shortcuts send text without the original key modifiers.
            self.record_edit(None, |app| app.paste_editor_link(&normalize_paste(text)));
        }
    }

    fn paste_editor_link(&mut self, text: &str) {
        let Some(url) = crate::url_paste::clipboard_url(text) else {
            self.insert_editor_text(text);
            return;
        };
        let title = crate::url_paste::fetch_title(url);
        let link = crate::url_paste::markdown_link(title.as_deref().unwrap_or(url), url);
        self.insert_editor_text(&link);
        if let Err(error) = title {
            self.status = format!("Pasted link using URL as title: {error}");
        }
    }

    fn handle_editor_indent(&mut self, unindent: bool) {
        let selection = self
            .editor_selection()
            .unwrap_or(self.editor_cursor..self.editor_cursor);
        let line_start = self.content[..selection.start]
            .rfind('\n')
            .map_or(0, |index| index + 1);
        let line_end = self.content[line_start..]
            .find('\n')
            .map_or(self.content.len(), |index| line_start + index);
        if !unindent
            && self.editor_selection().is_none()
            && crate::markdown::list_marker_end(&self.content[line_start..line_end]).is_none()
        {
            self.insert_editor_text("    ");
            return;
        }

        // A selection ending at the next line's start excludes that line.
        let end =
            if selection.end > selection.start && self.content[..selection.end].ends_with('\n') {
                selection.end - 1
            } else {
                selection.end
            };
        let starts: Vec<_> = std::iter::once(line_start)
            .chain(
                self.content[line_start..end]
                    .match_indices('\n')
                    .map(|(index, _)| line_start + index + 1),
            )
            .collect();
        let mut changed = false;
        for start in starts.into_iter().rev() {
            let removed = if unindent {
                if self.content[start..].starts_with('\t') {
                    1
                } else {
                    self.content[start..]
                        .bytes()
                        .take(4)
                        .take_while(|byte| *byte == b' ')
                        .count()
                }
            } else {
                0
            };
            let replacement = if unindent { "" } else { "    " };
            if removed == 0 && replacement.is_empty() {
                continue;
            }
            self.content
                .replace_range(start..start + removed, replacement);
            for position in std::iter::once(&mut self.editor_cursor)
                .chain(self.editor_selection_anchor.iter_mut())
            {
                if *position >= start {
                    *position = position.saturating_sub(removed).max(start) + replacement.len();
                }
            }
            changed = true;
        }
        if changed {
            self.mark_dirty();
        }
    }

    fn handle_editor_enter(&mut self) {
        if self.editor_selection().is_some() {
            self.insert_editor_text("\n");
            return;
        }

        let line_start = self.content[..self.editor_cursor]
            .rfind('\n')
            .map_or(0, |start| start + 1);
        let line_end = self.content[self.editor_cursor..]
            .find('\n')
            .map_or(self.content.len(), |end| self.editor_cursor + end);
        let line = &self.content[line_start..line_end];
        let Some(marker_end) = crate::markdown::list_marker_end(line) else {
            self.insert_editor_text("\n");
            return;
        };
        let indent_end = line.len() - line.trim_start().len();
        let checkbox_end = crate::markdown::checkbox_marker_end(&line[marker_end..]);
        let text_start = marker_end + checkbox_end.unwrap_or(0);
        let text_start =
            text_start + line[text_start..].len() - line[text_start..].trim_start().len();

        if self.editor_cursor <= line_start + text_start && !line[text_start..].trim().is_empty() {
            let checkbox = checkbox_end.map_or("", |_| "[ ] ");
            let prefix = format!("{}{checkbox}", &line[..marker_end]);
            let insertion = format!("{prefix}\n");
            self.editor_cursor = line_start;
            self.insert_editor_text(&insertion);
            self.editor_cursor = line_start + prefix.len();
            return;
        }

        if self.editor_cursor != line_end {
            self.insert_editor_text("\n");
            return;
        }

        if line[text_start..].trim().is_empty() {
            self.content
                .replace_range(line_start..self.editor_cursor, "");
            self.editor_cursor = line_start;
            self.editor_selection_anchor = None;
            self.mark_dirty();
            return;
        }

        let marker = &line[indent_end..marker_end];
        let marker = if let Some(digits) = marker.strip_suffix(". ") {
            digits
                .parse::<u128>()
                .ok()
                .and_then(|number| number.checked_add(1))
                .map_or_else(|| marker.to_owned(), |number| format!("{number}. "))
        } else {
            marker.to_owned()
        };
        let checkbox = checkbox_end.map_or("", |_| "[ ] ");
        let continuation = format!("\n{}{marker}{checkbox}", &line[..indent_end]);
        self.insert_editor_text(&continuation);
    }

    fn cut_editor_selection(&mut self) {
        let Some(selection) = self.editor_selection() else {
            self.status = "No text selected".into();
            return;
        };
        let text = self.content[selection.clone()].to_owned();
        self.clipboard.set_text(text.clone());
        self.content.replace_range(selection.clone(), "");
        self.editor_cursor = selection.start;
        self.editor_selection_anchor = None;
        self.mark_dirty();
        self.status = format!("Cut {} characters", text.chars().count());
    }

    fn move_editor_cursor(&mut self, key: KeyCode, by_word: bool) {
        match key {
            KeyCode::Left if by_word => {
                self.editor_cursor = previous_word_boundary(&self.content, self.editor_cursor)
            }
            KeyCode::Right if by_word => {
                self.editor_cursor = next_word_boundary(&self.content, self.editor_cursor)
            }
            KeyCode::Left => {
                self.editor_cursor = previous_boundary(&self.content, self.editor_cursor)
            }
            KeyCode::Right => self.editor_cursor = next_boundary(&self.content, self.editor_cursor),
            KeyCode::Up => self.move_editor_vertical(-1),
            KeyCode::Down => self.move_editor_vertical(1),
            _ => {}
        }
    }

    fn extend_viewer_selection(&mut self, key: KeyCode, by_word: bool) {
        self.viewer_selection_anchor
            .get_or_insert(self.viewer_cursor);
        self.viewer_cursor = self.viewer_cursor_after(key, by_word);
        self.viewer_follow_selection = true;
    }

    fn move_viewer_cursor(&mut self, key: KeyCode, by_word: bool) {
        self.viewer_selection_anchor = None;
        self.viewer_cursor = self.viewer_cursor_after(key, by_word);
        self.viewer_follow_selection = true;
    }

    fn viewer_cursor_after(&self, key: KeyCode, by_word: bool) -> usize {
        match key {
            // The viewer renders the note source verbatim, so word boundaries in
            // the content are always visible cursor positions.
            KeyCode::Left if by_word => previous_word_boundary(&self.content, self.viewer_cursor),
            KeyCode::Right if by_word => next_word_boundary(&self.content, self.viewer_cursor),
            KeyCode::Left => self
                .viewer_text_cells
                .iter()
                .rev()
                .find(|cell| cell.end == self.viewer_cursor)
                .map_or_else(
                    || previous_boundary(&self.content, self.viewer_cursor),
                    |cell| cell.start,
                ),
            KeyCode::Right => self
                .viewer_text_cells
                .iter()
                .find(|cell| cell.start == self.viewer_cursor)
                .map_or_else(
                    || next_boundary(&self.content, self.viewer_cursor),
                    |cell| cell.end,
                ),
            KeyCode::Up => self.viewer_vertical_cursor(-1),
            KeyCode::Down => self.viewer_vertical_cursor(1),
            _ => self.viewer_cursor,
        }
    }

    fn viewer_vertical_cursor(&self, delta: i16) -> usize {
        let current = self
            .viewer_text_cells
            .iter()
            .find(|cell| cell.start == self.viewer_cursor)
            .or_else(|| {
                self.viewer_text_cells
                    .iter()
                    .rev()
                    .find(|cell| cell.end == self.viewer_cursor)
            });
        let Some(current) = current else {
            return move_vertical(&self.content, self.viewer_cursor, isize::from(delta));
        };
        let target_row = current.row.saturating_add_signed(delta);
        self.viewer_text_cells
            .iter()
            .filter(|cell| cell.row == target_row)
            .min_by_key(|cell| cell.column.abs_diff(current.column))
            .map_or_else(
                || move_vertical(&self.content, self.viewer_cursor, isize::from(delta)),
                |cell| cell.start,
            )
    }

    /// Resets per-note text state after the note content was replaced.
    fn reset_note_state(&mut self) {
        self.reset_edit_history();
        self.editor_selection_anchor = None;
        self.viewer_cursor = 0;
        self.viewer_selection_anchor = None;
        self.viewer_follow_selection = false;
        self.mouse_selection = None;
        self.mouse_selection_origin = None;
        self.mouse_pending_link = None;
    }

    fn move_editor_vertical(&mut self, delta: isize) {
        self.editor_cursor = move_vertical(&self.content, self.editor_cursor, delta);
    }

    fn handle_mouse(&mut self, mouse: MouseEvent, scans: &Sender<ScanResult>) {
        let group = self.edit_group;
        let changed = self.record_edit(None, |app| app.handle_mouse_event(mouse, scans));
        // Pointer motion does not interrupt the current typing group.
        if !changed && mouse.kind == MouseEventKind::Moved {
            self.edit_group = group;
        }
    }

    fn handle_mouse_event(&mut self, mouse: MouseEvent, scans: &Sender<ScanResult>) {
        if self.show_settings || self.confirm_delete || self.new_folder.is_some() {
            return;
        }
        if self.show_help {
            if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                self.show_help = false;
            }
            return;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self.viewer_area.contains((mouse.column, mouse.row).into()) {
                    self.pane = Pane::Viewer;
                    let target = if self.editing {
                        MouseSelectionTarget::Editor
                    } else {
                        MouseSelectionTarget::Viewer
                    };
                    if let Some(offset) = self.mouse_text_offset(target, mouse.column, mouse.row) {
                        self.mouse_selection = Some(target);
                        self.mouse_selection_origin = Some((mouse.column, mouse.row));
                        match target {
                            MouseSelectionTarget::Viewer => {
                                self.viewer_cursor = offset;
                                self.viewer_selection_anchor = Some(offset);
                                self.viewer_follow_selection = false;
                                self.mouse_pending_link = self
                                    .viewer_link_cells
                                    .iter()
                                    .find(|(column, row, _)| {
                                        *column == mouse.column && *row == mouse.row
                                    })
                                    .and_then(|(_, _, index)| self.viewer_links.get(*index))
                                    .map(|link| link.target.clone());
                            }
                            MouseSelectionTarget::Editor => {
                                self.editor_cursor = offset;
                                self.editor_selection_anchor = Some(offset);
                            }
                        }
                    }
                } else if let Some(index) = list_item_at(
                    self.folder_area,
                    mouse.column,
                    mouse.row,
                    self.folder_list_offset,
                    self.folder_rows().len(),
                ) {
                    let disclosure_clicked = self.folder_rows().get(index).is_some_and(|row| {
                        let disclosure_column =
                            self.folder_area.x.saturating_add(5).saturating_add(
                                (row.depth.saturating_mul(2)).min(u16::MAX as usize) as u16,
                            );
                        row.has_children
                            && (disclosure_column..disclosure_column.saturating_add(2))
                                .contains(&mouse.column)
                    });
                    self.selected_folder_row = index;
                    self.pane = Pane::Folders;
                    if disclosure_clicked {
                        self.toggle_selected_folder();
                    } else {
                        self.open_selection(scans);
                    }
                } else if let Some(index) = list_item_at(
                    self.notes_area,
                    mouse.column,
                    mouse.row,
                    self.note_list_offset,
                    self.notes.len(),
                ) {
                    self.selected_note = index;
                    self.pane = Pane::Notes;
                    self.load_selected_note();
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => self.update_mouse_selection(mouse),
            MouseEventKind::Up(MouseButton::Left) => {
                self.update_mouse_selection(mouse);
                let open_link = self.mouse_selection == Some(MouseSelectionTarget::Viewer)
                    && self.viewer_selection().is_none();
                self.mouse_selection = None;
                self.mouse_selection_origin = None;
                if open_link {
                    if let Some(target) = self.mouse_pending_link.take() {
                        self.open_note_link(&target);
                    }
                } else {
                    self.mouse_pending_link = None;
                }
            }
            MouseEventKind::ScrollUp => self.handle_mouse_scroll(mouse, -3),
            MouseEventKind::ScrollDown => self.handle_mouse_scroll(mouse, 3),
            _ => {}
        }
    }

    fn update_mouse_selection(&mut self, mouse: MouseEvent) {
        let Some(target) = self.mouse_selection else {
            return;
        };
        let top = self.viewer_area.y;
        let bottom = self.viewer_area.bottom().saturating_sub(1);
        if matches!(mouse.kind, MouseEventKind::Drag(MouseButton::Left)) && mouse.row <= top {
            match target {
                MouseSelectionTarget::Viewer => self.scroll_viewer(-1),
                MouseSelectionTarget::Editor => {
                    self.editor_scroll = self.editor_scroll.saturating_sub(1)
                }
            }
        } else if matches!(mouse.kind, MouseEventKind::Drag(MouseButton::Left))
            && mouse.row >= bottom
        {
            match target {
                MouseSelectionTarget::Viewer => self.scroll_viewer(1),
                MouseSelectionTarget::Editor => {
                    self.editor_scroll = self.editor_scroll.saturating_add(1)
                }
            }
        }
        let anchor = match target {
            MouseSelectionTarget::Viewer => self.viewer_selection_anchor,
            MouseSelectionTarget::Editor => self.editor_selection_anchor,
        };
        if self.mouse_selection_origin == Some((mouse.column, mouse.row)) {
            let Some(anchor) = anchor else {
                return;
            };
            match target {
                MouseSelectionTarget::Viewer => self.viewer_cursor = anchor,
                MouseSelectionTarget::Editor => self.editor_cursor = anchor,
            }
            return;
        }
        let Some(offset) = self.mouse_text_offset(target, mouse.column, mouse.row) else {
            return;
        };
        match target {
            MouseSelectionTarget::Viewer => self.viewer_cursor = offset,
            MouseSelectionTarget::Editor => self.editor_cursor = offset,
        }
    }

    fn mouse_text_offset(
        &self,
        target: MouseSelectionTarget,
        column: u16,
        row: u16,
    ) -> Option<usize> {
        let cells = match target {
            MouseSelectionTarget::Viewer => &self.viewer_text_cells,
            MouseSelectionTarget::Editor => &self.editor_text_cells,
        };
        let nearest_row = cells
            .iter()
            .map(|cell| cell.row)
            .min_by_key(|cell_row| cell_row.abs_diff(row))?;
        let first = cells.iter().find(|cell| cell.row == nearest_row)?;
        let cell = cells
            .iter()
            .filter(|cell| cell.row == nearest_row)
            .min_by_key(|cell| cell.column.abs_diff(column))?;
        let last = cells.iter().rev().find(|cell| cell.row == nearest_row)?;
        if column > last.column {
            return Some(last.end);
        }
        let cell = if column <= first.column { first } else { cell };
        Some(cell.start)
    }

    fn handle_mouse_scroll(&mut self, mouse: MouseEvent, delta: isize) {
        if self.viewer_area.contains((mouse.column, mouse.row).into()) {
            self.pane = Pane::Viewer;
            self.scroll_viewer(delta);
        } else if self.notes_area.contains((mouse.column, mouse.row).into()) {
            self.pane = Pane::Notes;
            self.move_selection(delta);
        } else if self.folder_area.contains((mouse.column, mouse.row).into()) {
            self.pane = Pane::Folders;
            self.move_selection(delta);
        }
    }

    fn move_selection(&mut self, delta: isize) {
        match self.pane {
            Pane::Folders => {
                self.selected_folder_row =
                    move_index(self.selected_folder_row, self.folder_rows().len(), delta);
            }
            Pane::Notes => {
                self.selected_note = move_index(self.selected_note, self.notes.len(), delta);
                self.load_selected_note();
            }
            Pane::Viewer => self.scroll_viewer(delta),
        }
    }

    fn scroll_viewer(&mut self, delta: isize) {
        self.viewer_follow_selection = false;
        self.viewer_scroll = self
            .viewer_scroll
            .saturating_add_signed(delta.clamp(i16::MIN as isize, i16::MAX as isize) as i16)
            .min(self.viewer_max_scroll);
    }

    fn move_viewer_page(&mut self, direction: isize) {
        self.viewer_selection_anchor = None;
        for _ in 0..self.viewer_page_size {
            self.viewer_cursor = move_vertical(&self.content, self.viewer_cursor, direction);
        }
        self.scroll_viewer(direction * self.viewer_page_size as isize);
        self.viewer_follow_selection = true;
    }

    fn open_selection(&mut self, scans: &Sender<ScanResult>) {
        if self.pane == Pane::Folders {
            let Some(entry) = self
                .folder_rows()
                .get(self.selected_folder_row)
                .map(|row| row.entry.clone())
            else {
                return;
            };
            if let FolderEntry::NoteFolder(folder) = entry {
                if folder != self.active_folder {
                    self.switch_note_folder(folder, scans);
                    if let Err(error) = config::selected_note_folder(self.root()) {
                        self.status = format!("Unable to remember note folder: {error:#}");
                    }
                } else {
                    self.folder_filter = FolderFilter::AllNotes;
                    self.apply_search();
                }
            } else {
                self.folder_filter = match entry {
                    FolderEntry::AllNotes => FolderFilter::AllNotes,
                    FolderEntry::Directory(path) => FolderFilter::Directory(path),
                    FolderEntry::NoteFolder(_) => unreachable!(),
                };
                self.apply_search();
            }
            self.pane = Pane::Notes;
            return;
        }
        if self.pane != Pane::Notes {
            return;
        }
        if self.load_selected_note() {
            self.pane = Pane::Viewer;
        }
    }

    fn expand_selected_folder(&mut self) {
        let Some(row) = self.folder_rows().get(self.selected_folder_row).cloned() else {
            return;
        };
        if row.has_children
            && let FolderEntry::Directory(path) = row.entry
        {
            self.expanded_subfolders.insert(path);
        }
    }

    fn toggle_selected_folder(&mut self) {
        let Some(row) = self.folder_rows().get(self.selected_folder_row).cloned() else {
            return;
        };
        if let FolderEntry::Directory(path) = row.entry {
            if !row.has_children {
                return;
            }
            if row.expanded {
                self.expanded_subfolders.remove(&path);
            } else {
                self.expanded_subfolders.insert(path);
            }
        }
    }

    fn close_or_select_parent_folder(&mut self) {
        let Some(row) = self.folder_rows().get(self.selected_folder_row).cloned() else {
            return;
        };
        if let FolderEntry::Directory(path) = &row.entry
            && row.has_children
            && row.expanded
        {
            self.expanded_subfolders.remove(path);
            return;
        }
        let parent = match row.entry {
            FolderEntry::AllNotes => FolderEntry::NoteFolder(self.active_folder),
            FolderEntry::Directory(path) if path.as_os_str().is_empty() => {
                FolderEntry::NoteFolder(self.active_folder)
            }
            FolderEntry::Directory(path) => {
                FolderEntry::Directory(path.parent().unwrap_or_else(|| Path::new("")).to_path_buf())
            }
            FolderEntry::NoteFolder(_) => return,
        };
        if let Some(index) = self
            .folder_rows()
            .iter()
            .position(|row| row.entry == parent)
        {
            self.selected_folder_row = index;
        }
    }

    fn load_selected_note(&mut self) -> bool {
        let path = self
            .notes
            .get(self.selected_note)
            .map(|note| note.relative_path.clone());
        if let Some(path) = path {
            self.capture_note_position();
            let previous_position = if self.current_note.as_deref() == Some(path.as_path()) {
                self.current_note_position()
            } else {
                None
            };
            match read_note(self.root(), &path) {
                Ok(content) => {
                    self.content = content.clone();
                    self.reset_note_state();
                    self.persisted_content = content;
                    self.current_note = Some(path.clone());
                    self.dirty = false;
                    self.dirty_since = None;
                    self.external_conflict = false;
                    self.editor_cursor = self.content.len();
                    self.editor_scroll = 0;
                    self.editor_horizontal_scroll = 0;
                    self.viewer_scroll = 0;
                    if let Some(position) = previous_position {
                        self.restore_note_position(&position);
                    } else {
                        self.record_note_navigation(path.clone());
                    }
                    self.status = path.display().to_string();
                    self.sync_note_search_from_list();
                    return true;
                }
                Err(error) => {
                    self.content.clear();
                    self.reset_note_state();
                    self.current_note = None;
                    self.status = error.to_string();
                }
            }
        }
        false
    }

    fn current_note_position(&self) -> Option<NoteHistoryEntry> {
        self.current_note.as_ref().map(|path| NoteHistoryEntry {
            path: path.clone(),
            editor_cursor: self.editor_cursor,
            editor_scroll: self.editor_scroll,
            editor_horizontal_scroll: self.editor_horizontal_scroll,
            viewer_scroll: self.viewer_scroll,
        })
    }

    fn capture_note_position(&mut self) {
        let Some(position) = self.current_note_position() else {
            return;
        };
        let Some(index) = self.note_history_index else {
            return;
        };
        if self
            .note_history
            .get(index)
            .is_some_and(|entry| entry.path == position.path)
        {
            self.note_history[index] = position;
        }
    }

    fn record_note_navigation(&mut self, path: PathBuf) {
        let keep = self.note_history_index.map_or(0, |index| index + 1);
        self.note_history.truncate(keep);
        self.note_history.push(NoteHistoryEntry {
            path,
            editor_cursor: self.editor_cursor,
            editor_scroll: self.editor_scroll,
            editor_horizontal_scroll: self.editor_horizontal_scroll,
            viewer_scroll: self.viewer_scroll,
        });
        self.note_history_index = Some(self.note_history.len() - 1);
    }

    fn restore_note_position(&mut self, position: &NoteHistoryEntry) {
        self.editor_cursor = position.editor_cursor.min(self.content.len());
        while !self.content.is_char_boundary(self.editor_cursor) {
            self.editor_cursor -= 1;
        }
        self.editor_scroll = position.editor_scroll;
        self.editor_horizontal_scroll = position.editor_horizontal_scroll;
        self.viewer_scroll = position.viewer_scroll;
    }

    fn navigate_note_history(&mut self, delta: isize) {
        if self.dirty {
            self.save_note();
            if self.dirty {
                return;
            }
        }
        self.capture_note_position();
        let Some(current) = self.note_history_index else {
            return;
        };
        let target_index = current
            .saturating_add_signed(delta)
            .min(self.note_history.len().saturating_sub(1));
        if target_index == current {
            return;
        }
        let entry = self.note_history[target_index].clone();
        if !self
            .all_notes
            .iter()
            .any(|note| note.relative_path == entry.path)
        {
            self.status = format!("History note was not found: {}", entry.path.display());
            return;
        }

        self.search_query.clear();
        self.searching = false;
        self.reveal_note_folder(&entry.path);
        self.note_list_offset = 0;
        match read_note(self.root(), &entry.path) {
            Ok(content) => {
                self.content = content.clone();
                self.reset_note_state();
                self.persisted_content = content;
                self.current_note = Some(entry.path.clone());
                self.dirty = false;
                self.dirty_since = None;
                self.external_conflict = false;
                self.restore_note_position(&entry);
                self.viewer_heading = None;
                self.note_history_index = Some(target_index);
                self.status = entry.path.display().to_string();
                self.sync_note_search_from_list();
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    fn activate_viewer_position(&mut self) {
        let cursor = self.viewer_cursor;
        let target = self
            .viewer_links
            .iter()
            .find(|link| link.range.start <= cursor && cursor <= link.range.end)
            .map(|link| link.target.clone());
        if let Some(target) = target {
            self.open_note_link(&target);
            return;
        }
        if self.toggle_checkbox_at(cursor) {
            return;
        }
        self.status = "No link or checkbox at the cursor".into();
    }

    fn toggle_checkbox_at(&mut self, cursor: usize) -> bool {
        let cursor = cursor.min(self.content.len());
        let line_start = self.content[..cursor]
            .rfind('\n')
            .map_or(0, |index| index + 1);
        let line_end = self.content[cursor..]
            .find('\n')
            .map_or(self.content.len(), |index| cursor + index);
        let line = &self.content[line_start..line_end];
        let Some(bracket) = ["[ ]", "[-]", "[x]", "[X]"]
            .iter()
            .filter_map(|marker| line.find(marker))
            .min()
        else {
            return false;
        };
        if !line[..bracket].trim_start().chars().all(|character| {
            character.is_ascii_digit() || matches!(character, '-' | '+' | '*' | '.' | ' ')
        }) {
            return false;
        }
        if line[bracket + 3..]
            .chars()
            .next()
            .is_some_and(|character| !character.is_whitespace())
        {
            return false;
        }
        // A partial [-] checkbox completes like an unchecked one.
        let checked = line[bracket..].starts_with("[x]") || line[bracket..].starts_with("[X]");
        let replacement = if checked { " " } else { "x" };
        self.content.replace_range(
            line_start + bracket + 1..line_start + bracket + 2,
            replacement,
        );
        self.mark_dirty();
        self.status = if checked {
            "Checkbox unchecked".into()
        } else {
            "Checkbox checked".into()
        };
        true
    }

    fn open_note_link(&mut self, target: &NoteLinkTarget) {
        if let NoteLinkTarget::SourceOffset(offset) = target {
            if self.editing {
                self.editor_cursor = (*offset).min(self.content.len());
                self.editor_selection_anchor = None;
            } else {
                self.viewer_cursor = (*offset).min(self.content.len());
                self.viewer_selection_anchor = None;
                self.viewer_follow_selection = true;
            }
            self.status = "Followed footnote".into();
            return;
        }
        if let NoteLinkTarget::Uri(uri) = target {
            let result = Command::new(if cfg!(target_os = "macos") {
                "open"
            } else {
                "xdg-open"
            })
            .arg(uri)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
            self.status = match result {
                Ok(_) => format!("Opened link: {uri}"),
                Err(error) => format!("Could not open link: {error}"),
            };
            return;
        }
        let heading = match target {
            NoteLinkTarget::Path(target) => target.split_once('#').and_then(|(_, heading)| {
                (!heading.is_empty())
                    .then(|| percent_decode_str(heading).decode_utf8_lossy().into_owned())
            }),
            NoteLinkTarget::Legacy(_) | NoteLinkTarget::Wiki(_) => None,
            NoteLinkTarget::Uri(_) | NoteLinkTarget::SourceOffset(_) => unreachable!(),
        };
        let Some(relative) = self.resolve_note_link(target) else {
            self.status = "Linked note was not found".into();
            return;
        };

        self.search_query.clear();
        self.searching = false;
        if !self
            .all_notes
            .iter()
            .any(|note| note.relative_path == relative)
        {
            self.status = format!("Linked note was not found: {}", relative.display());
            return;
        }
        self.reveal_note_folder(&relative);
        self.note_list_offset = 0;
        if self.load_selected_note() {
            self.pane = Pane::Viewer;
            self.viewer_heading = heading;
        }
    }

    fn resolve_note_link(&self, target: &NoteLinkTarget) -> Option<PathBuf> {
        let notes = if self.all_notes.is_empty() {
            &self.notes
        } else {
            &self.all_notes
        };
        match target {
            NoteLinkTarget::Path(target) => {
                let target = percent_decode_str(target.split('#').next().unwrap_or(target))
                    .decode_utf8_lossy();
                let target = target.strip_prefix("file://").unwrap_or(&target);
                let path = Path::new(target);
                let relative = if path.is_absolute() {
                    path.strip_prefix(self.root()).ok()?.to_path_buf()
                } else {
                    let base = self
                        .current_note
                        .as_deref()
                        .and_then(Path::parent)
                        .unwrap_or_else(|| Path::new(""));
                    normalize_relative_path(base, path)?
                };
                notes
                    .iter()
                    .find(|note| paths_equal_case_insensitive(&note.relative_path, &relative))
                    .map(|note| note.relative_path.clone())
            }
            NoteLinkTarget::Legacy(target) => {
                let name = percent_decode_str(
                    target
                        .strip_prefix("note://")
                        .unwrap_or(target)
                        .split('#')
                        .next()
                        .unwrap_or(target)
                        .trim_end_matches('@'),
                )
                .decode_utf8_lossy();
                notes
                    .iter()
                    .find(|note| legacy_link_name(&note.name()) == legacy_link_name(&name))
                    .map(|note| note.relative_path.clone())
            }
            NoteLinkTarget::Wiki(target) => {
                let target = target.split('|').next().unwrap_or(target).trim();
                let target = target.split('#').next().unwrap_or(target).trim();
                let root_relative = target.starts_with('/');
                let target = target.trim_start_matches('/');
                let path = Path::new(target);
                let qualified = path.components().count() > 1;
                let base = self
                    .current_note
                    .as_deref()
                    .and_then(Path::parent)
                    .unwrap_or_else(|| Path::new(""));
                let expected = if qualified {
                    normalize_relative_path(if root_relative { Path::new("") } else { base }, path)
                        .map(|path| path.with_extension(""))
                } else {
                    None
                };
                notes
                    .iter()
                    .filter(|note| {
                        note.relative_path.file_stem().is_some_and(|stem| {
                            stem.to_string_lossy().eq_ignore_ascii_case(
                                path.file_stem()
                                    .unwrap_or(path.as_os_str())
                                    .to_string_lossy()
                                    .as_ref(),
                            )
                        })
                    })
                    .min_by_key(|note| {
                        if expected.as_ref().is_some_and(|expected| {
                            paths_equal_case_insensitive(
                                &note.relative_path.with_extension(""),
                                expected,
                            )
                        }) {
                            0
                        } else if note.relative_path.parent() == Some(base) {
                            1
                        } else {
                            2
                        }
                    })
                    .map(|note| note.relative_path.clone())
            }
            NoteLinkTarget::Uri(_) | NoteLinkTarget::SourceOffset(_) => None,
        }
    }

    fn start_scan(&mut self, scans: &Sender<ScanResult>) {
        self.loading = true;
        self.status = format!("Scanning {}...", self.note_folders[self.active_folder].name);
        self.scan_generation = self.scan_generation.wrapping_add(1);
        spawn_scan(
            self.active_folder,
            self.scan_generation,
            self.root().to_path_buf(),
            self.uses_subfolders(),
            self.ignored_subfolder_patterns.clone(),
            scans.clone(),
        );
    }

    fn invalidate_scans(&mut self) {
        self.scan_generation = self.scan_generation.wrapping_add(1);
        self.loading = false;
    }

    fn switch_note_folder(&mut self, folder: usize, scans: &Sender<ScanResult>) {
        self.active_folder = folder;
        self.selected_folder_row = folder;
        self.subfolders.clear();
        self.folder_filter = FolderFilter::AllNotes;
        self.expanded_subfolders.clear();
        self.expanded_subfolders.insert(PathBuf::new());
        self.search_query.clear();
        self.searching = false;
        self.all_notes.clear();
        self.notes.clear();
        self.content.clear();
        self.reset_note_state();
        self.current_note = None;
        self.remembered_note = None;
        self.viewer_scroll = 0;
        self.note_history.clear();
        self.note_history_index = None;
        self.start_scan(scans);
    }

    fn prompt_for_subfolder(&mut self) {
        let parent = if self.pane == Pane::Folders {
            match self
                .folder_rows()
                .get(self.selected_folder_row)
                .map(|row| &row.entry)
            {
                Some(FolderEntry::Directory(path)) => path.clone(),
                Some(FolderEntry::NoteFolder(index)) if *index != self.active_folder => {
                    self.status = "Press Enter to activate this note root first".into();
                    return;
                }
                _ => PathBuf::new(),
            }
        } else {
            match &self.folder_filter {
                FolderFilter::AllNotes => PathBuf::new(),
                FolderFilter::Directory(path) => path.clone(),
            }
        };
        if !self.uses_subfolders() {
            self.status = "Enable “Use note subfolders” in QOwnNotes to create subfolders".into();
            return;
        }
        self.prompt_for_folder(NewFolderTarget::Subfolder(parent));
    }

    fn prompt_for_folder(&mut self, target: NewFolderTarget) {
        if self.loading {
            self.status = "Wait for the note scan to finish before creating a folder".into();
            return;
        }
        self.new_folder = Some(NewFolderPrompt {
            target,
            input: String::new(),
            error: None,
        });
    }

    fn handle_new_folder_key(&mut self, key: KeyEvent, scans: &Sender<ScanResult>) {
        let Some(mut prompt) = self.new_folder.take() else {
            return;
        };
        match key.code {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                self.save_note();
                let result = if self.dirty {
                    Err(anyhow::anyhow!(
                        "Save the current note before switching folders"
                    ))
                } else {
                    match &prompt.target {
                        NewFolderTarget::Subfolder(parent) => {
                            self.create_subfolder(parent, prompt.input.trim())
                        }
                        NewFolderTarget::NoteRoot => {
                            self.add_note_root(Path::new(prompt.input.trim()), scans)
                        }
                    }
                };
                match result {
                    Ok(()) => return,
                    Err(error) => prompt.error = Some(format!("{error:#}")),
                }
            }
            KeyCode::Backspace => {
                prompt.input.pop();
                prompt.error = None;
            }
            KeyCode::Char('v') if key.modifiers == KeyModifiers::CONTROL => {
                if let Some(text) = self.clipboard.text() {
                    prompt.paste(&text);
                }
            }
            KeyCode::Char(character)
                if !character.is_control()
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                prompt.input.push(character);
                prompt.error = None;
            }
            _ => {}
        }
        self.new_folder = Some(prompt);
    }

    fn create_subfolder(&mut self, parent: &Path, name: &str) -> anyhow::Result<()> {
        validate_folder_name(name)?;
        let patterns = scan::subfolder_patterns(&self.ignored_subfolder_patterns);
        if scan::is_ignored_subfolder(name.as_ref(), &patterns) {
            anyhow::bail!("This folder name is reserved or ignored by the note scanner");
        }
        let directory = writable_note_directory(self.root(), parent)?;
        fs::create_dir(directory.join(name)).context("Cannot create folder")?;

        let relative = parent.join(name);
        if let Err(index) = self.subfolders.binary_search(&relative) {
            self.subfolders.insert(index, relative.clone());
        }
        self.select_directory(&relative);
        self.folder_filter = FolderFilter::Directory(relative.clone());
        self.search_query.clear();
        self.apply_search();
        self.pane = Pane::Folders;
        self.status = format!("Created {}", relative.display());
        Ok(())
    }

    fn add_note_root(&mut self, path: &Path, scans: &Sender<ScanResult>) -> anyhow::Result<()> {
        let Some((parent, name)) = path
            .parent()
            .zip(path.file_name())
            .filter(|_| path.is_absolute())
        else {
            anyhow::bail!("Enter an absolute path with a folder name");
        };
        validate_folder_name(name.to_str().context("Invalid folder name")?)?;
        let path = parent.join(name);
        match fs::create_dir(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("Cannot create note root"),
        }
        let folder = config::local_note_folder(&path)?;
        if self
            .note_folders
            .iter()
            .any(|existing| existing.path == folder.path)
        {
            anyhow::bail!("This note root is already listed");
        }
        config::add_note_root(&folder.path).context("Cannot save note root in TUI config")?;
        self.note_folders.push(folder);
        self.switch_note_folder(self.note_folders.len() - 1, scans);
        self.pane = Pane::Folders;
        Ok(())
    }

    fn create_note(&mut self) {
        let title = naming::new_note_title(Local::now().naive_local());
        let directory = match &self.folder_filter {
            FolderFilter::AllNotes => Path::new(""),
            FolderFilter::Directory(path) => path,
        };
        let relative = directory.join(format!("{title}.md"));
        let parent = match writable_note_directory(self.root(), directory) {
            Ok(parent) => parent,
            Err(error) => {
                self.status = format!("Unable to create {}: {error:#}", relative.display());
                return;
            }
        };
        let path = parent.join(relative.file_name().unwrap_or(relative.as_os_str()));
        let content = naming::initial_content(&title);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                use std::io::Write;
                if let Err(error) = file.write_all(content.as_bytes()) {
                    let _ = fs::remove_file(&path);
                    self.status = format!("Unable to create {}: {error}", relative.display());
                    return;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                self.status = format!("Unable to create {}: {error}", relative.display());
                return;
            }
        }

        self.search_query.clear();
        self.searching = false;
        match scan::scan_with_subfolders(
            self.root(),
            self.uses_subfolders(),
            &self.ignored_subfolder_patterns,
        ) {
            Ok(mut inventory) => {
                self.invalidate_scans();
                sort_notes(&mut inventory.notes, self.note_sort);
                self.all_notes = inventory.notes;
                self.subfolders = inventory.subfolders;
                self.notes = self
                    .all_notes
                    .iter()
                    .filter(|note| self.note_matches_folder(note))
                    .cloned()
                    .collect();
                self.selected_note = self
                    .notes
                    .iter()
                    .position(|note| note.relative_path == relative)
                    .unwrap_or(0);
                self.note_list_offset = 0;
                if self.load_selected_note() {
                    self.pane = Pane::Viewer;
                    self.editor_cursor = self.content.len();
                    self.start_editing();
                    self.editor_scroll = 0;
                    self.editor_horizontal_scroll = 0;
                    self.status = format!("Created {}", relative.display());
                }
            }
            Err(error) => self.status = format!("Unable to refresh notes: {error:#}"),
        }
    }

    fn reveal_note_folder(&mut self, relative: &Path) {
        let directory = relative
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .to_path_buf();
        self.select_directory(&directory);
        self.folder_filter = FolderFilter::Directory(directory.clone());
        self.notes = self
            .all_notes
            .iter()
            .filter(|note| self.note_matches_folder(note))
            .cloned()
            .collect();
        self.selected_note = self
            .notes
            .iter()
            .position(|note| note.relative_path == relative)
            .unwrap_or(0);
    }

    fn select_directory(&mut self, directory: &Path) {
        self.expanded_subfolders
            .extend(directory.ancestors().map(Path::to_path_buf));
        if let Some(index) = self
            .folder_rows()
            .iter()
            .position(|row| matches!(&row.entry, FolderEntry::Directory(path) if path == directory))
        {
            self.selected_folder_row = index;
        }
    }

    fn delete_current_note(&mut self) {
        self.confirm_delete = false;
        let Some(relative) = self.current_note.clone() else {
            return;
        };
        let path = self.root().join(&relative);
        let status = match trash::delete(&path) {
            Ok(()) => format!("Moved {} to trash", relative.display()),
            Err(trash_error) => match fs::remove_file(&path) {
                Ok(()) => format!("Permanently deleted {}", relative.display()),
                Err(delete_error) => {
                    self.status = format!(
                        "Unable to delete {}: trash: {trash_error}; file: {delete_error}",
                        relative.display()
                    );
                    return;
                }
            },
        };

        self.all_notes.retain(|note| note.relative_path != relative);
        self.invalidate_scans();
        self.notes.retain(|note| note.relative_path != relative);
        let previous_history_path = self.note_history_index.and_then(|index| {
            self.note_history[..index]
                .iter()
                .rev()
                .find(|entry| entry.path != relative)
                .map(|entry| entry.path.clone())
        });
        self.note_history.retain(|entry| entry.path != relative);
        self.note_history_index = previous_history_path.and_then(|path| {
            self.note_history
                .iter()
                .rposition(|entry| entry.path == path)
        });
        self.selected_note = self.selected_note.min(self.notes.len().saturating_sub(1));
        if self.notes.is_empty() {
            self.content.clear();
            self.reset_note_state();
            self.persisted_content.clear();
            self.current_note = None;
            self.viewer_scroll = 0;
            self.sync_note_search_from_list();
        } else {
            self.current_note = None;
            self.load_selected_note();
        }
        self.status = status;
    }

    fn tick(&mut self) {
        self.check_external_change();
        if self.dirty
            && self
                .dirty_since
                .is_some_and(|since| since.elapsed() >= self.save_interval)
        {
            self.save_note();
        }
    }

    fn check_external_change(&mut self) {
        let Some(relative) = self.current_note.clone() else {
            return;
        };
        match read_note(self.root(), &relative) {
            Ok(disk_content) if disk_content != self.persisted_content => {
                if self.dirty {
                    self.external_conflict = true;
                    self.status =
                        "Note changed outside the app; Esc cannot save until resolved".into();
                } else {
                    self.content = disk_content.clone();
                    self.reset_note_state();
                    self.persisted_content = disk_content;
                    self.update_search_text(&relative);
                    self.editor_cursor = self.editor_cursor.min(self.content.len());
                    while !self.content.is_char_boundary(self.editor_cursor) {
                        self.editor_cursor -= 1;
                    }
                    self.viewer_scroll = 0;
                    self.update_note_search();
                    self.status = format!("Reloaded {} after external change", relative.display());
                }
            }
            Ok(_) => self.external_conflict = false,
            Err(error) => {
                self.external_conflict = true;
                self.status = format!("Note changed outside the app: {error}");
            }
        }
    }

    fn save_note(&mut self) {
        if !self.dirty {
            return;
        }
        self.check_external_change();
        if self.external_conflict {
            return;
        }
        let Some(relative) = self.current_note.clone() else {
            return;
        };
        let renamed = naming::automatic_relative_path(self.root(), &relative, &self.content);
        if renamed != relative
            && let Err(error) = fs::rename(self.root().join(&relative), self.root().join(&renamed))
        {
            self.status = format!(
                "Unable to rename {} to {}: {error}",
                relative.display(),
                renamed.display()
            );
            return;
        }
        let path = self.root().join(&renamed);
        match fs::write(&path, self.content.as_bytes()) {
            Ok(()) => {
                self.invalidate_scans();
                self.persisted_content.clone_from(&self.content);
                self.dirty = false;
                self.dirty_since = None;
                self.current_note = Some(renamed.clone());
                self.update_note_after_save(&relative, &renamed);
                self.status = format!("Saved {}", renamed.display());
            }
            Err(error) => {
                if renamed != relative {
                    let _ = fs::rename(&path, self.root().join(&relative));
                }
                self.status = format!("Unable to save {}: {error}", renamed.display());
            }
        }
    }

    fn update_note_after_save(&mut self, previous: &Path, current: &Path) {
        let Ok(metadata) = fs::metadata(self.root().join(current)) else {
            return;
        };
        let search_text: std::sync::Arc<str> = self.persisted_content.to_lowercase().into();
        for note in self
            .all_notes
            .iter_mut()
            .filter(|note| note.relative_path == previous)
        {
            note.relative_path = current.to_path_buf();
            note.size = metadata.len();
            note.modified = metadata
                .modified()
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            note.search_text_lowercase = search_text.clone();
        }
        for entry in self
            .note_history
            .iter_mut()
            .filter(|entry| entry.path == previous)
        {
            entry.path = current.to_path_buf();
        }
        sort_notes(&mut self.all_notes, self.note_sort);
        let terms = search_terms(&self.search_query);
        self.notes = self
            .all_notes
            .iter()
            .filter(|note| self.note_matches_folder(note))
            .filter(|note| note.matches_search(&terms))
            .cloned()
            .collect();
        self.selected_note = self
            .notes
            .iter()
            .position(|note| note.relative_path == current)
            .unwrap_or_else(|| self.selected_note.min(self.notes.len().saturating_sub(1)));
    }

    fn prepare_external_editor(&mut self) -> Option<Command> {
        self.save_note();
        if self.dirty {
            return None;
        }
        let relative = self.current_note.as_ref()?;
        // Absolute paths also prevent filenames starting with '-' becoming options.
        let result = self
            .root()
            .join(relative)
            .canonicalize()
            .context("cannot access note for external editing")
            .and_then(|path| external_editor::command(&path));
        match result {
            Ok(command) => Some(command),
            Err(error) => {
                self.status = format!("Unable to open external editor: {error:#}");
                None
            }
        }
    }

    fn edit_externally(&mut self, terminal: &mut TerminalGuard) -> std::io::Result<()> {
        let Some(mut command) = self.prepare_external_editor() else {
            return Ok(());
        };
        let result = terminal.with_suspended(|| command.status())?;
        self.external_editor_finished(result);
        Ok(())
    }

    fn external_editor_finished(&mut self, result: std::io::Result<std::process::ExitStatus>) {
        // Even a failing editor may have written changes before exiting.
        let reloaded = self.reload_note();
        if reloaded && let Some(relative) = self.current_note.clone() {
            self.invalidate_scans();
            self.update_note_after_save(&relative, &relative);
            self.status = format!("Reloaded {} after external editing", relative.display());
        }
        match result {
            Ok(status) if status.success() => {}
            Ok(status) => self.status = format!("External editor exited with {status}"),
            Err(error) => self.status = format!("Unable to run external editor: {error}"),
        }
    }

    fn reload_note(&mut self) -> bool {
        let Some(relative) = self.current_note.clone() else {
            return false;
        };
        match read_note(self.root(), &relative) {
            Ok(content) => {
                self.content = content.clone();
                self.reset_note_state();
                self.persisted_content = content;
                self.update_search_text(&relative);
                self.editor_cursor = self.content.len();
                self.dirty = false;
                self.dirty_since = None;
                self.external_conflict = false;
                self.update_note_search();
                self.status = format!("Reloaded {}; local edits discarded", relative.display());
                true
            }
            Err(error) => {
                self.status = error.to_string();
                false
            }
        }
    }

    fn update_search_text(&mut self, relative: &Path) {
        let text: std::sync::Arc<str> = self.persisted_content.to_lowercase().into();
        for note in self
            .all_notes
            .iter_mut()
            .chain(self.notes.iter_mut())
            .filter(|note| note.relative_path == relative)
        {
            note.search_text_lowercase = text.clone();
        }
    }

    fn next_pane(&mut self) {
        self.pane = match self.pane {
            Pane::Folders => Pane::Notes,
            Pane::Notes => Pane::Viewer,
            Pane::Viewer => Pane::Folders,
        };
    }

    fn previous_pane(&mut self) {
        self.pane = match self.pane {
            Pane::Folders => Pane::Viewer,
            Pane::Notes => Pane::Folders,
            Pane::Viewer => Pane::Notes,
        };
    }
}

impl NewFolderPrompt {
    fn paste(&mut self, text: &str) {
        if text.chars().any(char::is_control) {
            self.error = Some("Paste a single line without control characters".into());
        } else {
            self.input.push_str(text);
            self.error = None;
        }
    }
}

pub fn run(mut terminal: TerminalGuard, config: Config) -> anyhow::Result<()> {
    let (scan_tx, scan_rx) = mpsc::channel();
    let remembered_note = config::remembered_note(&config.note_folders[config.active_folder].path)?;
    let mut app = App::new(config);
    app.remembered_note = remembered_note;
    app.start_scan(&scan_tx);
    let events = Events::new(scan_rx);

    while !app.should_quit {
        terminal.draw(|frame| ui::draw(frame, &mut app))?;
        match events.next()? {
            Event::Key(key) => app.handle_key(key, &scan_tx),
            Event::Mouse(mouse) => app.handle_mouse(mouse, &scan_tx),
            Event::Paste(text) => app.handle_paste(&text),
            Event::ScanFinished((folder, generation, result)) => {
                app.scan_event_finished(folder, generation, result)
            }
            Event::Tick => app.tick(),
            Event::Resize => {}
        }
        if std::mem::take(&mut app.external_editor_requested) {
            app.edit_externally(&mut terminal)?;
        }
    }
    config::selected_note(app.root(), app.current_note.as_deref())
}

fn spawn_scan(
    folder: usize,
    generation: u64,
    root: PathBuf,
    include_subfolders: bool,
    ignored_subfolder_patterns: Vec<String>,
    sender: Sender<ScanResult>,
) {
    thread::spawn(move || {
        let result =
            scan::scan_with_subfolders(&root, include_subfolders, &ignored_subfolder_patterns)
                .map_err(|error| format!("Scan failed: {error:#}"));
        let _ = sender.send((folder, generation, result));
    });
}

fn read_note(root: &Path, relative: &Path) -> Result<String, NoteReadError> {
    let path = root.join(relative);
    let bytes = fs::read(&path)?;
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    String::from_utf8(bytes.to_vec())
        .map_err(|_| NoteReadError::InvalidUtf8(relative.to_path_buf()))
}

fn writable_note_directory(root: &Path, relative: &Path) -> anyhow::Result<PathBuf> {
    let mut directory = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            anyhow::bail!("unsafe note subfolder: {}", relative.display());
        };
        directory.push(part);
        let metadata = fs::symlink_metadata(&directory)
            .with_context(|| format!("cannot access note subfolder {}", relative.display()))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            anyhow::bail!("unsafe note subfolder: {}", relative.display());
        }
    }
    let canonical_root = root
        .canonicalize()
        .with_context(|| format!("cannot access note root {}", root.display()))?;
    let canonical_directory = directory
        .canonicalize()
        .with_context(|| format!("cannot access note subfolder {}", relative.display()))?;
    if !canonical_directory.starts_with(&canonical_root) {
        anyhow::bail!(
            "note subfolder is outside the note root: {}",
            relative.display()
        );
    }
    Ok(canonical_directory)
}

fn validate_folder_name(name: &str) -> anyhow::Result<()> {
    if name.is_empty()
        || name.ends_with(['.', ' '])
        || name.chars().any(|character| {
            character.is_control()
                || matches!(
                    character,
                    '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*'
                )
        })
    {
        anyhow::bail!("Enter one folder name without path separators or invalid characters");
    }
    Ok(())
}

fn previous_boundary(content: &str, cursor: usize) -> usize {
    content[..cursor]
        .char_indices()
        .next_back()
        .map_or(0, |(index, _)| index)
}

fn next_boundary(content: &str, cursor: usize) -> usize {
    content[cursor..]
        .chars()
        .next()
        .map_or(cursor, |character| cursor + character.len_utf8())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Whitespace,
    Word,
    Punctuation,
}

fn grapheme_class(grapheme: &str) -> CharClass {
    let character = grapheme.chars().next().unwrap_or(' ');
    if character.is_whitespace() {
        CharClass::Whitespace
    } else if character.is_alphanumeric() || character == '_' {
        CharClass::Word
    } else {
        CharClass::Punctuation
    }
}

/// Returns the start of the next word, skipping the rest of the current word or
/// punctuation run and any whitespace that follows it.
fn next_word_boundary(content: &str, cursor: usize) -> usize {
    let mut graphemes = content[cursor..]
        .grapheme_indices(true)
        .map(|(index, grapheme)| (index, grapheme_class(grapheme)))
        .peekable();
    let Some(&(_, class)) = graphemes.peek() else {
        return cursor;
    };
    if class != CharClass::Whitespace {
        while graphemes.next_if(|&(_, next)| next == class).is_some() {}
    }
    while graphemes
        .next_if(|&(_, next)| next == CharClass::Whitespace)
        .is_some()
    {}
    graphemes
        .peek()
        .map_or(content.len(), |&(index, _)| cursor + index)
}

/// Returns the start of the previous word, skipping any whitespace before the
/// cursor and then the preceding word or punctuation run.
fn previous_word_boundary(content: &str, cursor: usize) -> usize {
    let mut graphemes = content[..cursor]
        .grapheme_indices(true)
        .rev()
        .map(|(index, grapheme)| (index, grapheme_class(grapheme)))
        .peekable();
    while graphemes
        .next_if(|&(_, previous)| previous == CharClass::Whitespace)
        .is_some()
    {}
    let Some(&(_, class)) = graphemes.peek() else {
        return 0;
    };
    let mut start = cursor;
    while let Some((index, _)) = graphemes.next_if(|&(_, previous)| previous == class) {
        start = index;
    }
    start
}

fn move_vertical(content: &str, cursor: usize, delta: isize) -> usize {
    let before = &content[..cursor];
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    let column = content[line_start..cursor].chars().count();
    let target_start = if delta < 0 {
        if line_start == 0 {
            return 0;
        }
        content[..line_start - 1]
            .rfind('\n')
            .map_or(0, |index| index + 1)
    } else {
        let Some(next) = content[cursor..].find('\n') else {
            return content.len();
        };
        cursor + next + 1
    };
    let target_end = content[target_start..]
        .find('\n')
        .map_or(content.len(), |index| target_start + index);
    content[target_start..target_end]
        .char_indices()
        .nth(column)
        .map_or(target_end, |(offset, _)| target_start + offset)
}

fn selection_range(anchor: Option<usize>, cursor: usize) -> Option<std::ops::Range<usize>> {
    let anchor = anchor?;
    (anchor != cursor).then(|| anchor.min(cursor)..anchor.max(cursor))
}

fn normalize_paste(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn move_index(current: usize, count: usize, delta: isize) -> usize {
    if count == 0 {
        return 0;
    }
    current.saturating_add_signed(delta).min(count - 1)
}

fn list_item_at(area: Rect, column: u16, row: u16, offset: usize, count: usize) -> Option<usize> {
    let inside = column > area.x
        && column < area.right().saturating_sub(1)
        && row > area.y
        && row < area.bottom().saturating_sub(1);
    if !inside {
        return None;
    }
    let index = offset + usize::from(row - area.y - 1);
    (index < count).then_some(index)
}

fn normalize_relative_path(base: &Path, path: &Path) -> Option<PathBuf> {
    let mut normalized = base.to_path_buf();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => normalized.push(part),
            Component::ParentDir => {
                normalized.pop().then_some(())?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(normalized)
}

fn paths_equal_case_insensitive(left: &Path, right: &Path) -> bool {
    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}

fn legacy_link_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect::<String>()
        .to_lowercase()
}

fn sort_notes(notes: &mut [Note], sort: NoteSort) {
    notes.sort_by(|left, right| match sort {
        NoteSort::LastModified => right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.relative_path.cmp(&right.relative_path)),
        NoteSort::Alphabetical { descending } => {
            let left_name = left.name();
            let right_name = right.name();
            let order = left_name
                .to_lowercase()
                .cmp(&right_name.to_lowercase())
                .then_with(|| left.relative_path.cmp(&right.relative_path));
            if descending { order.reverse() } else { order }
        }
    });
}

fn search_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut term = String::new();
    let mut quoted = false;
    for character in query.chars() {
        match character {
            '"' => quoted = !quoted,
            character if character.is_whitespace() && !quoted => {
                if !term.is_empty() {
                    terms.push(term.to_lowercase());
                    term.clear();
                }
            }
            character => term.push(character),
        }
    }
    if !term.is_empty() {
        terms.push(term.to_lowercase());
    }
    terms
}

fn note_search_matches(content: &str, query: &str) -> Vec<Range<usize>> {
    let mut matches = search_terms(query)
        .into_iter()
        .flat_map(|term| {
            RegexBuilder::new(&regex::escape(&term))
                .case_insensitive(true)
                .build()
                .into_iter()
                .flat_map(move |regex| {
                    regex
                        .find_iter(content)
                        .map(|found| found.start()..found.end())
                        .collect::<Vec<_>>()
                })
        })
        .collect::<Vec<_>>();
    matches.sort_by_key(|range| (range.start, range.end));
    matches.dedup();
    matches
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::mpsc,
        time::{Duration, SystemTime},
    };

    use crate::{
        config::{Config, NoteFolder, NoteSort},
        notes::{model::Note, scan},
        theme::Theme,
    };
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::{
        Terminal,
        backend::TestBackend,
        layout::{Position, Rect},
        style::Modifier,
    };

    use super::{
        App, FolderEntry, FolderFilter, Pane, list_item_at, move_index, search_terms, sort_notes,
    };
    use crate::markdown::NoteLinkTarget;

    #[test]
    fn selection_stays_in_bounds() {
        assert_eq!(move_index(0, 0, 1), 0);
        assert_eq!(move_index(0, 3, -1), 0);
        assert_eq!(move_index(2, 3, 1), 2);
        assert_eq!(move_index(1, 3, 1), 2);
    }

    #[test]
    fn search_terms_keep_quoted_phrases_together() {
        assert_eq!(
            search_terms("project \"release plan\""),
            ["project", "release plan"]
        );
    }

    #[test]
    fn searches_note_names_and_text_with_all_terms() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("Project Alpha.md"), "milestones").unwrap();
        fs::write(root.path().join("meeting.md"), "Project Alpha release plan").unwrap();
        fs::write(root.path().join("unrelated.md"), "Project notes").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::Alphabetical { descending: false },
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));

        app.search_query = "project alpha".into();
        app.apply_search();
        let paths: Vec<_> = app
            .notes
            .iter()
            .map(|note| note.relative_path.as_path())
            .collect();

        assert_eq!(
            paths,
            [Path::new("meeting.md"), Path::new("Project Alpha.md")]
        );

        app.search_query = "\"release plan\"".into();
        app.apply_search();
        assert_eq!(app.notes.len(), 1);
        assert_eq!(app.notes[0].relative_path, Path::new("meeting.md"));
    }

    #[test]
    fn arrow_keys_navigate_note_list_search_results() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("first.md"), "matching first").unwrap();
        fs::write(root.path().join("second.md"), "matching second").unwrap();
        fs::write(root.path().join("unrelated.md"), "other").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::Alphabetical { descending: false },
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.searching = true;
        app.search_query = "matching".into();
        app.apply_search();
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &scan_tx);

        assert!(app.searching);
        assert_eq!(app.search_query, "matching");
        assert_eq!(app.notes.len(), 2);
        assert_eq!(app.selected_note, 1);
        assert_eq!(app.current_note.as_deref(), Some(Path::new("second.md")));
        assert_eq!(app.content, "matching second");

        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &scan_tx);

        assert!(app.searching);
        assert_eq!(app.selected_note, 0);
        assert_eq!(app.current_note.as_deref(), Some(Path::new("first.md")));
        assert_eq!(app.content, "matching first");
    }

    #[test]
    fn list_search_is_reused_as_an_in_note_search() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("note.md"),
            "before Matching after matching",
        )
        .unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));

        app.search_query = "matching".into();
        app.apply_search();

        assert_eq!(app.note_search_query, "matching");
        assert_eq!(app.note_search_match, Some(7..15));
        assert_eq!(app.note_search_match_count, 2);
        assert_eq!(app.viewer_cursor, 7);
    }

    #[test]
    fn viewer_and_editor_find_without_changing_the_note_filter_or_content() {
        let mut app = App::new(Config {
            note_folders: vec![],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = "one target two TARGET".into();
        app.persisted_content.clone_from(&app.content);
        app.current_note = Some("note.md".into());
        app.pane = Pane::Viewer;
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.handle_key(
            KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
            &scan_tx,
        );
        for character in "target".chars() {
            app.handle_key(
                KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
                &scan_tx,
            );
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &scan_tx);

        assert!(!app.searching);
        assert!(app.search_query.is_empty());
        assert_eq!(app.note_search_match, Some(4..10));
        assert_eq!(app.note_search_match_count, 2);

        app.handle_key(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE), &scan_tx);
        assert_eq!(app.note_search_match, Some(15..21));
        assert_eq!(app.viewer_cursor, 15);

        app.editing = true;
        app.editor_cursor = 0;
        app.handle_key(
            KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
            &scan_tx,
        );
        assert!(!app.note_searching);
        assert_eq!(app.content, "/one target two TARGET");

        app.handle_key(
            KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
            &scan_tx,
        );
        assert!(app.note_searching);
        assert_eq!(app.content, "/one target two TARGET");
    }

    #[test]
    fn escape_clears_retained_search_and_restores_all_notes() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("first.md"), "matching").unwrap();
        fs::write(root.path().join("second.md"), "other").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.search_query = "matching".into();
        app.apply_search();
        assert_eq!(app.notes.len(), 1);
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &scan_tx);

        assert!(!app.searching);
        assert!(app.search_query.is_empty());
        assert_eq!(app.notes.len(), 2);
    }

    #[test]
    fn folder_filter_shows_only_direct_notes_and_searches_within_them() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("work/archive")).unwrap();
        fs::write(root.path().join("root.md"), "matching").unwrap();
        fs::write(root.path().join("work/current.md"), "matching").unwrap();
        fs::write(root.path().join("work/other.md"), "other").unwrap();
        fs::write(root.path().join("work/archive/old.md"), "matching").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::Alphabetical { descending: false },
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));

        app.folder_filter = FolderFilter::Directory("work".into());
        app.apply_search();
        assert_eq!(
            app.notes
                .iter()
                .map(|note| note.relative_path.as_path())
                .collect::<Vec<_>>(),
            [Path::new("work/current.md"), Path::new("work/other.md")]
        );

        app.search_query = "matching".into();
        app.apply_search();
        assert_eq!(app.notes.len(), 1);
        assert_eq!(app.notes[0].relative_path, Path::new("work/current.md"));

        app.folder_filter = FolderFilter::AllNotes;
        app.apply_search();
        assert_eq!(app.notes.len(), 3);

        app.search_query.clear();
        app.folder_filter = FolderFilter::Directory("".into());
        app.apply_search();
        assert_eq!(app.notes.len(), 1);
        assert_eq!(app.notes[0].relative_path, Path::new("root.md"));
    }

    #[test]
    fn folder_tree_expands_nested_directories() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("work/archive")).unwrap();
        fs::create_dir(root.path().join("personal")).unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));

        assert!(
            !app.folder_rows()
                .iter()
                .any(|row| row.entry == FolderEntry::Directory("work/archive".into()))
        );
        app.selected_folder_row = app
            .folder_rows()
            .iter()
            .position(|row| row.entry == FolderEntry::Directory("work".into()))
            .unwrap();
        app.expand_selected_folder();

        assert!(
            app.folder_rows()
                .iter()
                .any(|row| row.entry == FolderEntry::Directory("work/archive".into()))
        );
    }

    fn folder_creation_app(root: &Path, show_subfolders: bool) -> App {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.into(),
                show_subfolders,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: vec![r"^\.".into()],
        });
        app.scan_finished(0, Ok(scan::scan(root).unwrap()));
        app
    }

    #[test]
    fn creates_folders_under_the_root_and_highlighted_directory() {
        let root = tempfile::tempdir().unwrap();
        let mut app = folder_creation_app(root.path(), true);
        let (scan_tx, _scan_rx) = mpsc::channel();
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let new_folder = KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT);

        app.handle_key(new_folder, &scan_tx);
        app.handle_paste("Work");
        app.handle_key(enter, &scan_tx);
        assert!(root.path().join("Work").is_dir());
        assert_eq!(app.folder_filter, FolderFilter::Directory("Work".into()));
        assert_eq!(app.pane, Pane::Folders);

        // The highlighted folder, not a previously active filter, is the parent.
        app.folder_filter = FolderFilter::AllNotes;
        app.handle_key(new_folder, &scan_tx);
        app.handle_paste("Project notes");
        app.handle_key(enter, &scan_tx);

        let path = PathBuf::from("Work/Project notes");
        assert!(root.path().join(&path).is_dir());
        assert!(app.new_folder.is_none());
        assert_eq!(app.folder_filter, FolderFilter::Directory(path.clone()));
        assert_eq!(
            app.folder_rows()[app.selected_folder_row].entry,
            FolderEntry::Directory(path.clone())
        );
        assert_eq!(app.subfolders, [PathBuf::from("Work"), path]);
        app.create_note();
        assert_eq!(
            app.current_note.as_deref().and_then(Path::parent),
            Some(Path::new("Work/Project notes"))
        );
    }

    #[test]
    fn invalid_or_duplicate_folder_names_keep_the_prompt_open() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("Existing")).unwrap();
        fs::write(root.path().join("file.md"), "# Existing").unwrap();
        let mut app = folder_creation_app(root.path(), true);
        let (scan_tx, _scan_rx) = mpsc::channel();

        for name in [
            "",
            "..",
            "../escape",
            "a/b",
            r"a\b",
            ".hidden",
            "media",
            "Existing",
            "file.md",
        ] {
            app.handle_key(
                KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT),
                &scan_tx,
            );
            app.handle_paste(name);
            app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &scan_tx);
            assert!(app.new_folder.as_ref().unwrap().error.is_some(), "{name}");
            app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &scan_tx);
            assert!(app.new_folder.is_none());
        }
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
        assert_eq!(app.folder_filter, FolderFilter::AllNotes);
    }

    #[test]
    fn subfolder_creation_respects_disabled_subfolders() {
        let root = tempfile::tempdir().unwrap();
        let mut app = folder_creation_app(root.path(), false);
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.handle_key(
            KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT),
            &scan_tx,
        );

        assert!(app.new_folder.is_none());
        assert!(app.status.contains("Use note subfolders"));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_to_create_a_folder_through_a_replaced_symlink_parent() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let work = root.path().join("Work");
        fs::create_dir(&work).unwrap();
        let mut app = folder_creation_app(root.path(), true);
        fs::remove_dir(&work).unwrap();
        std::os::unix::fs::symlink(outside.path(), &work).unwrap();

        assert!(app.create_subfolder(Path::new("Work"), "Outside").is_err());
        assert!(!outside.path().join("Outside").exists());
    }

    #[test]
    fn clicking_folder_disclosure_toggles_expansion_without_filtering() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("work/archive")).unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            ignored_subfolder_patterns: Vec::new(),
            save_interval_seconds: 10,
            theme: Theme::default(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.folder_area = Rect::new(0, 0, 30, 10);
        let work_index = app
            .folder_rows()
            .iter()
            .position(|row| row.entry == FolderEntry::Directory("work".into()))
            .unwrap();
        let work_row = app.folder_area.y + 1 + work_index as u16;
        let disclosure_column = app.folder_area.x + 5 + 4;
        let (scan_tx, _scan_rx) = mpsc::channel();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: disclosure_column,
            row: work_row,
            modifiers: KeyModifiers::NONE,
        };

        app.handle_mouse(click, &scan_tx);

        assert_eq!(app.pane, Pane::Folders);
        assert_eq!(app.folder_filter, FolderFilter::AllNotes);
        assert!(
            app.folder_rows()
                .iter()
                .any(|row| { row.entry == FolderEntry::Directory("work/archive".into()) })
        );

        app.handle_mouse(click, &scan_tx);
        assert!(
            !app.folder_rows()
                .iter()
                .any(|row| { row.entry == FolderEntry::Directory("work/archive".into()) })
        );
    }

    #[test]
    fn disabled_subfolder_support_ignores_nested_notes_and_tree_rows() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("work")).unwrap();
        fs::write(root.path().join("root.md"), "root").unwrap();
        fs::write(root.path().join("work/nested.md"), "nested").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: false,
            }],
            active_folder: 0,
            note_sort: NoteSort::Alphabetical { descending: false },
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });

        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));

        assert_eq!(app.notes.len(), 1);
        assert_eq!(app.notes[0].relative_path, Path::new("root.md"));
        assert!(app.subfolders.is_empty());
        assert_eq!(
            app.folder_rows()
                .iter()
                .map(|row| row.entry.clone())
                .collect::<Vec<_>>(),
            [FolderEntry::NoteFolder(0)]
        );

        app.create_note();
        assert_eq!(app.all_notes.len(), 2);
        assert!(
            app.all_notes
                .iter()
                .all(|note| note.relative_path.parent() == Some(Path::new("")))
        );
    }

    #[test]
    fn ignores_stale_scan_generations() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_generation = 2;

        app.scan_event_finished(
            0,
            1,
            Ok(scan::NoteInventory {
                notes: Vec::new(),
                subfolders: vec!["stale".into()],
            }),
        );
        assert!(app.subfolders.is_empty());

        app.scan_event_finished(
            0,
            2,
            Ok(scan::NoteInventory {
                notes: Vec::new(),
                subfolders: vec!["current".into()],
            }),
        );
        assert_eq!(app.subfolders, [PathBuf::from("current")]);
    }

    #[test]
    fn viewer_scrolling_stays_in_bounds() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.viewer_max_scroll = 10;

        app.scroll_viewer(4);
        assert_eq!(app.viewer_scroll, 4);
        app.scroll_viewer(20);
        assert_eq!(app.viewer_scroll, 10);
        app.scroll_viewer(-20);
        assert_eq!(app.viewer_scroll, 0);
    }

    #[test]
    fn viewer_page_keys_scroll_and_move_the_cursor() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.pane = Pane::Viewer;
        app.content = "zero\none\ntwo\nthree\nfour\nfive\nsix\nseven\neight".into();
        app.viewer_cursor = "ze".len();
        app.viewer_page_size = 3;
        app.viewer_max_scroll = 10;
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.handle_key(
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            &scan_tx,
        );
        assert_eq!(app.viewer_scroll, 3);
        assert_eq!(&app.content[..app.viewer_cursor], "zero\none\ntwo\nth");
        assert!(app.viewer_follow_selection);

        app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE), &scan_tx);
        assert_eq!(app.viewer_scroll, 0);
        assert_eq!(&app.content[..app.viewer_cursor], "ze");
        assert!(app.viewer_follow_selection);
    }

    #[test]
    fn resolves_qownnotes_note_link_formats() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("folder")).unwrap();
        fs::write(root.path().join("folder/Source.md"), "source").unwrap();
        fs::write(root.path().join("folder/Relative note.md"), "relative").unwrap();
        fs::write(root.path().join("Other note.md"), "other").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::Alphabetical { descending: false },
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.selected_note = app
            .notes
            .iter()
            .position(|note| note.relative_path == Path::new("folder/Source.md"))
            .unwrap();
        app.load_selected_note();

        assert_eq!(
            app.resolve_note_link(&NoteLinkTarget::Path("Relative%20note.md#Part".into())),
            Some("folder/Relative note.md".into())
        );
        assert_eq!(
            app.resolve_note_link(&NoteLinkTarget::Legacy("note://Other_note".into())),
            Some("Other note.md".into())
        );
        assert_eq!(
            app.resolve_note_link(&NoteLinkTarget::Wiki("/Other note#Heading|label".into())),
            Some("Other note.md".into())
        );
    }

    #[test]
    fn clicking_a_wrapped_viewer_link_opens_the_note() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("Source.md"),
            "Words before a [linked note](Target%20note.md#Section%20One) that can wrap.",
        )
        .unwrap();
        let target_content = format!("{}## Section One\nbody", "preface\n".repeat(12));
        fs::write(root.path().join("Target note.md"), &target_content).unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::Alphabetical { descending: false },
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.selected_note = app
            .notes
            .iter()
            .position(|note| note.relative_path == Path::new("Source.md"))
            .unwrap();
        app.load_selected_note();
        app.pane = Pane::Viewer;
        let mut terminal = Terminal::new(TestBackend::new(70, 12)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let (column, row, _) = app.viewer_link_cells[0];
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            },
            &scan_tx,
        );
        app.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            },
            &scan_tx,
        );

        assert_eq!(
            app.current_note.as_deref(),
            Some(Path::new("Target note.md"))
        );
        assert_eq!(app.content, target_content);
        assert_eq!(app.pane, Pane::Viewer);

        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert!(app.viewer_scroll > 0);
        assert!(app.viewer_heading.is_none());
    }

    #[test]
    fn dragging_across_wrapped_viewer_text_selects_source_text() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("note.md"),
            "alpha beta gamma delta epsilon zeta eta theta\nsecond line",
        )
        .unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.pane = Pane::Viewer;
        let mut terminal = Terminal::new(TestBackend::new(120, 10)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        for cell in &app.viewer_text_cells {
            let rendered = terminal
                .backend()
                .buffer()
                .cell((cell.column, cell.row))
                .unwrap()
                .symbol();
            if !rendered.is_empty() {
                assert_eq!(rendered, &app.content[cell.start..cell.end]);
            }
        }
        let start = app
            .viewer_text_cells
            .iter()
            .find(|cell| cell.start == 2)
            .copied()
            .unwrap();
        let end = app
            .viewer_text_cells
            .iter()
            .find(|cell| cell.start == 51)
            .copied()
            .unwrap();
        assert_ne!(start.row, end.row);
        let (scan_tx, _scan_rx) = mpsc::channel();

        for (kind, cell) in [
            (MouseEventKind::Down(MouseButton::Left), start),
            (MouseEventKind::Drag(MouseButton::Left), end),
            (MouseEventKind::Up(MouseButton::Left), end),
        ] {
            app.handle_mouse(
                MouseEvent {
                    kind,
                    column: cell.column,
                    row: cell.row,
                    modifiers: KeyModifiers::NONE,
                },
                &scan_tx,
            );
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
        }

        assert_eq!(app.viewer_selection(), Some(2..51));
        assert_eq!(
            &app.content[app.viewer_selection().unwrap()],
            "pha beta gamma delta epsilon zeta eta theta\nsecon"
        );
        assert_eq!(
            terminal.get_cursor_position().unwrap(),
            Position::new(end.column, end.row)
        );
    }

    #[test]
    fn viewer_cursor_stays_visible_while_moving_through_wrapped_text() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = (0..12)
            .map(|line| format!("line {line:02} {}", "wrapped words ".repeat(6)))
            .collect::<Vec<_>>()
            .join("\n\n");
        app.current_note = Some("note.md".into());
        app.pane = Pane::Viewer;
        let mut terminal = Terminal::new(TestBackend::new(120, 12)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let (scan_tx, _scan_rx) = mpsc::channel();

        for step in 0..40 {
            app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &scan_tx);
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let cell = app
                .viewer_text_cells
                .iter()
                .find(|cell| cell.start == app.viewer_cursor)
                .or_else(|| {
                    app.viewer_text_cells
                        .iter()
                        .rev()
                        .find(|cell| cell.end == app.viewer_cursor)
                });
            assert!(
                cell.is_some(),
                "step {step}: cursor {} not visible, scroll {}",
                app.viewer_cursor,
                app.viewer_scroll
            );
            let cell = cell.unwrap();
            let column = if cell.start == app.viewer_cursor {
                cell.column
            } else {
                cell.column
                    .saturating_add(1)
                    .min(app.viewer_area.right().saturating_sub(2))
            };
            assert_eq!(
                terminal.get_cursor_position().unwrap(),
                Position::new(column, cell.row),
                "step {step}: caret not on cursor cell"
            );
        }
        assert_eq!(app.viewer_cursor, app.content.len());
    }

    #[test]
    fn viewer_selection_highlights_exactly_the_selected_source_range() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = format!(
            "# Heading\n\n{}\n\nlast paragraph\n",
            "wrapped words ".repeat(8)
        );
        app.current_note = Some("note.md".into());
        app.pane = Pane::Viewer;
        let mut terminal = Terminal::new(TestBackend::new(120, 14)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), &scan_tx);
        for _ in 0..3 {
            app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &scan_tx);
        }
        for _ in 0..2 {
            app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT), &scan_tx);
        }
        for _ in 0..5 {
            app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT), &scan_tx);
        }
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();

        let selection = app.viewer_selection().expect("selection");
        assert!(app.content[selection.clone()].contains('\n'));
        let buffer = terminal.backend().buffer();
        for cell in &app.viewer_text_cells {
            if cell.start == cell.end {
                continue;
            }
            let rendered = buffer.cell((cell.column, cell.row)).unwrap();
            let expected = cell.start >= selection.start && cell.end <= selection.end;
            assert_eq!(
                rendered.modifier.contains(Modifier::REVERSED),
                expected,
                "cell {:?} at {:?} rendered {:?}",
                cell.start..cell.end,
                (cell.column, cell.row),
                rendered.symbol()
            );
        }
    }

    #[test]
    fn down_on_last_line_moves_to_note_end_in_viewer_and_editor() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.current_note = Some("note.md".into());
        app.pane = Pane::Viewer;
        let (scan_tx, _scan_rx) = mpsc::channel();
        let mut terminal = Terminal::new(TestBackend::new(90, 10)).unwrap();

        for content in ["first\ncafé last", "single line", "first\n", ""] {
            app.content = content.into();
            let start = content.rfind('\n').map_or(0, |index| index + 1);
            for editing in [false, true] {
                for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
                    app.editing = editing;
                    app.editor_cursor = start;
                    app.viewer_cursor = start;
                    app.editor_selection_anchor = None;
                    app.viewer_selection_anchor = None;
                    terminal
                        .draw(|frame| crate::ui::draw(frame, &mut app))
                        .unwrap();
                    app.handle_key(KeyEvent::new(KeyCode::Down, modifiers), &scan_tx);
                    let (cursor, selection) = if editing {
                        (app.editor_cursor, app.editor_selection())
                    } else {
                        (app.viewer_cursor, app.viewer_selection())
                    };
                    assert_eq!(cursor, content.len(), "{content:?}, editing={editing}");
                    let expected = (modifiers == KeyModifiers::SHIFT && start < content.len())
                        .then_some(start..content.len());
                    assert_eq!(selection, expected);
                }
            }
        }
    }

    #[test]
    fn up_on_first_line_moves_to_note_start_in_viewer_and_editor() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.current_note = Some("note.md".into());
        app.pane = Pane::Viewer;
        let (scan_tx, _scan_rx) = mpsc::channel();
        let mut terminal = Terminal::new(TestBackend::new(90, 10)).unwrap();

        for content in ["café first\nlast", "single line", "\nlast", ""] {
            app.content = content.into();
            let start = content.find('\n').unwrap_or(content.len());
            for editing in [false, true] {
                for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
                    app.editing = editing;
                    app.editor_cursor = start;
                    app.viewer_cursor = start;
                    app.editor_selection_anchor = None;
                    app.viewer_selection_anchor = None;
                    terminal
                        .draw(|frame| crate::ui::draw(frame, &mut app))
                        .unwrap();
                    app.handle_key(KeyEvent::new(KeyCode::Up, modifiers), &scan_tx);
                    let (cursor, selection) = if editing {
                        (app.editor_cursor, app.editor_selection())
                    } else {
                        (app.viewer_cursor, app.viewer_selection())
                    };
                    assert_eq!(cursor, 0, "{content:?}, editing={editing}");
                    let expected =
                        (modifiers == KeyModifiers::SHIFT && start > 0).then_some(0..start);
                    assert_eq!(selection, expected);
                }
            }
        }
    }

    #[test]
    fn viewer_arrow_keys_move_the_visible_cursor_and_shift_extends_selection() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = "first\nsecond".into();
        app.current_note = Some("note.md".into());
        app.pane = Pane::Viewer;
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &scan_tx);
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT), &scan_tx);

        assert_eq!(app.viewer_cursor, 7);
        assert_eq!(app.viewer_selection(), Some(1..7));

        let mut terminal = Terminal::new(TestBackend::new(90, 10)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let cursor_cell = app
            .viewer_text_cells
            .iter()
            .find(|cell| cell.start == app.viewer_cursor)
            .unwrap();
        assert_eq!(
            terminal.get_cursor_position().unwrap(),
            Position::new(cursor_cell.column, cursor_cell.row)
        );
    }

    #[test]
    fn viewer_control_arrows_move_the_cursor_by_word() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = "cafe\u{301} **bold** text\nnext".into();
        app.current_note = Some("note.md".into());
        app.pane = Pane::Viewer;
        let (scan_tx, _scan_rx) = mpsc::channel();
        let right = KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL);
        let left = KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL);

        let mut forward = Vec::new();
        for _ in 0..6 {
            app.handle_key(right, &scan_tx);
            forward.push(app.viewer_cursor);
        }
        let expected = [
            "cafe\u{301} ".len(),
            "cafe\u{301} **".len(),
            "cafe\u{301} **bold".len(),
            "cafe\u{301} **bold** ".len(),
            "cafe\u{301} **bold** text\n".len(),
            app.content.len(),
        ];
        assert_eq!(forward, expected);

        app.handle_key(left, &scan_tx);
        assert_eq!(app.viewer_cursor, "cafe\u{301} **bold** text\n".len());
        app.handle_key(
            KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT),
            &scan_tx,
        );
        assert_eq!(
            app.viewer_selection(),
            Some("cafe\u{301} **bold** ".len().."cafe\u{301} **bold** text\n".len())
        );
        app.handle_key(left, &scan_tx);
        assert_eq!(app.viewer_selection(), None);
        assert_eq!(app.viewer_cursor, "cafe\u{301} **bold".len());
    }

    #[test]
    fn dragging_on_the_last_visible_viewer_line_does_not_shift_the_viewport() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = (0..20)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        app.current_note = Some("note.md".into());
        app.pane = Pane::Viewer;
        let mut terminal = Terminal::new(TestBackend::new(50, 10)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let bottom_row = app.viewer_area.bottom() - 2;
        let start = app
            .viewer_text_cells
            .iter()
            .find(|cell| cell.row == bottom_row - 1)
            .copied()
            .unwrap();
        let end = app
            .viewer_text_cells
            .iter()
            .find(|cell| cell.row == bottom_row)
            .copied()
            .unwrap();
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: start.column,
                row: start.row,
                modifiers: KeyModifiers::NONE,
            },
            &scan_tx,
        );
        app.handle_mouse(
            MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: end.column,
                row: end.row,
                modifiers: KeyModifiers::NONE,
            },
            &scan_tx,
        );
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();

        assert_eq!(app.viewer_scroll, 0);
        assert!(app.viewer_selection().is_some());
    }

    #[test]
    fn mouse_selection_in_a_scrolled_viewer_starts_on_the_clicked_row() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = (0..30)
            .map(|line| format!("line {line:02} {}", "selectable text ".repeat(8)))
            .collect::<Vec<_>>()
            .join("\n");
        app.current_note = Some("note.md".into());
        app.pane = Pane::Viewer;
        let mut terminal = Terminal::new(TestBackend::new(120, 10)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        app.viewer_scroll = 8;
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let selected_row = app.viewer_area.y + 3;
        let row_cells = app
            .viewer_text_cells
            .iter()
            .filter(|cell| cell.row == selected_row)
            .copied()
            .collect::<Vec<_>>();
        let start = row_cells[2];
        let end = row_cells[8];
        let (scan_tx, _scan_rx) = mpsc::channel();

        for (kind, cell) in [
            (MouseEventKind::Down(MouseButton::Left), start),
            (MouseEventKind::Drag(MouseButton::Left), end),
            (MouseEventKind::Up(MouseButton::Left), end),
        ] {
            app.handle_mouse(
                MouseEvent {
                    kind,
                    column: cell.column,
                    row: cell.row,
                    modifiers: KeyModifiers::NONE,
                },
                &scan_tx,
            );
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
        }

        let buffer = terminal.backend().buffer();
        assert!(
            buffer
                .cell((start.column, selected_row))
                .unwrap()
                .modifier
                .contains(Modifier::REVERSED)
        );
        for row in app.viewer_area.y + 1..selected_row {
            assert!(
                !buffer
                    .cell((start.column, row))
                    .unwrap()
                    .modifier
                    .contains(Modifier::REVERSED),
                "selection unexpectedly starts on row {row}"
            );
        }
    }

    #[test]
    fn dragging_editor_text_selects_across_lines() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("note.md"), "alpha\nbeta").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.pane = Pane::Viewer;
        app.editing = true;
        let mut terminal = Terminal::new(TestBackend::new(90, 10)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let start = app
            .editor_text_cells
            .iter()
            .find(|cell| cell.start == 1)
            .copied()
            .unwrap();
        let end = app
            .editor_text_cells
            .iter()
            .find(|cell| cell.start == 8)
            .copied()
            .unwrap();
        let (scan_tx, _scan_rx) = mpsc::channel();

        for (kind, cell) in [
            (MouseEventKind::Down(MouseButton::Left), start),
            (MouseEventKind::Drag(MouseButton::Left), end),
            (MouseEventKind::Up(MouseButton::Left), end),
        ] {
            app.handle_mouse(
                MouseEvent {
                    kind,
                    column: cell.column,
                    row: cell.row,
                    modifiers: KeyModifiers::NONE,
                },
                &scan_tx,
            );
        }

        assert_eq!(app.editor_selection(), Some(1..8));
        assert_eq!(&app.content[app.editor_selection().unwrap()], "lpha\nbe");
    }

    #[test]
    fn editor_soft_wraps_and_keeps_the_cursor_visible() {
        let root = tempfile::tempdir().unwrap();
        let content = "abcdefghijklmnopqrstuvwxyz".repeat(4);
        fs::write(root.path().join("note.md"), &content).unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.pane = Pane::Viewer;
        app.editing = true;
        app.editor_cursor = content.len();
        app.editor_horizontal_scroll = 10;
        let mut terminal = Terminal::new(TestBackend::new(20, 8)).unwrap();

        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();

        assert_eq!(app.editor_horizontal_scroll, 0);
        assert!(app.editor_scroll > 0);
        assert!(
            app.editor_text_cells
                .iter()
                .any(|cell| cell.end == app.editor_cursor)
        );
        let first_row = app.editor_text_cells.iter().map(|cell| cell.row).min();
        let last_row = app.editor_text_cells.iter().map(|cell| cell.row).max();
        assert_ne!(first_row, last_row);
    }

    #[test]
    fn navigating_notes_loads_content_without_moving_focus() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("first.md"), "first").unwrap();
        fs::write(root.path().join("second.md"), "second").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.notes = vec![
            Note {
                relative_path: "first.md".into(),
                size: 5,
                modified: SystemTime::UNIX_EPOCH,
                search_text_lowercase: "first".into(),
            },
            Note {
                relative_path: "second.md".into(),
                size: 6,
                modified: SystemTime::UNIX_EPOCH,
                search_text_lowercase: "second".into(),
            },
        ];

        app.move_selection(1);

        assert_eq!(app.selected_note, 1);
        assert_eq!(app.content, "second");
        assert_eq!(app.current_note.as_deref(), Some(Path::new("second.md")));
        assert_eq!(app.pane, Pane::Notes);
    }

    #[test]
    fn shift_tab_cycles_pane_focus_backward() {
        let mut app = App::new(Config {
            note_folders: vec![],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.handle_key(
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
            &scan_tx,
        );
        assert_eq!(app.pane, Pane::Folders);

        app.handle_key(
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
            &scan_tx,
        );
        assert_eq!(app.pane, Pane::Viewer);
    }

    #[test]
    fn escape_leaves_the_editor_then_returns_to_the_note_list() {
        let mut app = App::new(Config {
            note_folders: vec![],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.pane = Pane::Viewer;
        app.editing = true;
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &scan_tx);
        assert!(!app.editing);
        assert_eq!(app.pane, Pane::Viewer);

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &scan_tx);
        assert_eq!(app.pane, Pane::Notes);
    }

    #[test]
    fn alt_arrows_navigate_history_and_restore_note_positions() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("first.md"), "first\nline").unwrap();
        fs::write(root.path().join("second.md"), "second\nline").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::Alphabetical { descending: false },
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        let (scan_tx, _scan_rx) = mpsc::channel();
        app.viewer_scroll = 4;
        app.editor_cursor = 2;
        app.editor_scroll = 1;
        app.editor_horizontal_scroll = 3;

        app.move_selection(1);
        app.viewer_scroll = 7;
        app.editor_cursor = 4;
        app.editor_scroll = 2;
        app.editor_horizontal_scroll = 5;
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT), &scan_tx);

        assert_eq!(app.current_note.as_deref(), Some(Path::new("first.md")));
        assert_eq!(app.selected_note, 0);
        assert_eq!(app.viewer_scroll, 4);
        assert_eq!(app.editor_cursor, 2);
        assert_eq!(app.editor_scroll, 1);
        assert_eq!(app.editor_horizontal_scroll, 3);

        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT), &scan_tx);

        assert_eq!(app.current_note.as_deref(), Some(Path::new("second.md")));
        assert_eq!(app.selected_note, 1);
        assert_eq!(app.viewer_scroll, 7);
        assert_eq!(app.editor_cursor, 4);
        assert_eq!(app.editor_scroll, 2);
        assert_eq!(app.editor_horizontal_scroll, 5);
    }

    #[test]
    fn selecting_a_note_after_going_back_discards_forward_history() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("first.md"), "first").unwrap();
        fs::write(root.path().join("second.md"), "second").unwrap();
        fs::write(root.path().join("third.md"), "third").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::Alphabetical { descending: false },
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        let (scan_tx, _scan_rx) = mpsc::channel();
        app.move_selection(1);
        app.move_selection(1);
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT), &scan_tx);

        app.move_selection(-1);
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT), &scan_tx);

        assert_eq!(app.current_note.as_deref(), Some(Path::new("first.md")));
        assert_eq!(app.note_history.len(), 3);
        assert_eq!(app.note_history_index, Some(2));
    }

    #[test]
    fn completed_scan_loads_the_first_note_into_the_preview() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("note.md"), "previewed").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        let notes = vec![Note {
            relative_path: "note.md".into(),
            size: 9,
            modified: SystemTime::UNIX_EPOCH,
            search_text_lowercase: "previewed".into(),
        }];

        app.scan_finished(
            0,
            Ok(scan::NoteInventory {
                notes,
                subfolders: Vec::new(),
            }),
        );

        assert_eq!(app.content, "previewed");
        assert_eq!(app.current_note.as_deref(), Some(Path::new("note.md")));
        assert_eq!(app.pane, Pane::Notes);
    }

    #[test]
    fn completed_scan_restores_the_remembered_note() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("first.md"), "first").unwrap();
        fs::write(root.path().join("second.md"), "second").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::Alphabetical { descending: false },
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.remembered_note = Some("second.md".into());

        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));

        assert_eq!(app.selected_note, 1);
        assert_eq!(app.content, "second");
        assert_eq!(app.current_note.as_deref(), Some(Path::new("second.md")));
        assert!(app.remembered_note.is_none());
    }

    #[test]
    fn enter_on_note_moves_focus_to_viewer() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("note.md"), "content").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.notes.push(Note {
            relative_path: "note.md".into(),
            size: 7,
            modified: SystemTime::UNIX_EPOCH,
            search_text_lowercase: "content".into(),
        });
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.open_selection(&scan_tx);

        assert_eq!(app.content, "content");
        assert_eq!(app.pane, Pane::Viewer);
    }

    #[test]
    fn e_on_note_list_opens_the_editor() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("note.md"), "content").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.notes.push(Note {
            relative_path: "note.md".into(),
            size: 7,
            modified: SystemTime::UNIX_EPOCH,
            search_text_lowercase: "content".into(),
        });
        app.load_selected_note();
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.handle_key(
            KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
            &scan_tx,
        );

        assert!(app.editing);
        assert_eq!(app.editor_cursor, app.content.len());
        assert_eq!(app.pane, Pane::Notes);
    }

    #[test]
    fn editing_from_the_viewer_keeps_the_cursor_position() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("note.md"), "first\nsecond\nthird").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.pane = Pane::Viewer;
        app.viewer_cursor = 8;
        app.viewer_selection_anchor = Some(2);
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.handle_key(
            KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
            &scan_tx,
        );

        assert!(app.editing);
        assert_eq!(app.editor_cursor, 8);
        assert_eq!(app.editor_selection(), Some(2..8));

        app.handle_editor_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        app.handle_editor_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

        assert!(!app.editing);
        assert_eq!(app.viewer_cursor, 9);
        assert!(app.viewer_selection().is_none());
    }

    #[test]
    fn deletion_requires_confirmation_and_can_be_cancelled() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("note.md"), "content").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.handle_key(
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
            &scan_tx,
        );

        assert!(app.confirm_delete);
        assert!(root.path().join("note.md").exists());

        app.handle_key(
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
            &scan_tx,
        );

        assert!(!app.confirm_delete);
        assert!(root.path().join("note.md").exists());
        assert_eq!(app.status, "Note deletion cancelled");
    }

    #[test]
    fn editor_changes_and_saves_a_note() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("note.md"), "content").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.notes.push(Note {
            relative_path: "note.md".into(),
            size: 7,
            modified: SystemTime::UNIX_EPOCH,
            search_text_lowercase: "content".into(),
        });
        app.load_selected_note();
        app.editing = true;
        app.editor_cursor = app.content.len();

        app.handle_editor_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        app.save_note();

        assert_eq!(
            fs::read_to_string(root.path().join("content!.md")).unwrap(),
            "content!"
        );
        assert!(!root.path().join("note.md").exists());
        assert_eq!(app.current_note.as_deref(), Some(Path::new("content!.md")));
        assert!(!app.dirty);
    }

    #[test]
    fn undo_and_redo_editor_changes() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("note.md"), "one").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.notes.push(Note {
            relative_path: "note.md".into(),
            size: 3,
            modified: SystemTime::UNIX_EPOCH,
            search_text_lowercase: "one".into(),
        });
        app.load_selected_note();
        app.pane = Pane::Viewer;
        app.editing = true;
        app.editor_cursor = app.content.len();
        let (tx, _rx) = mpsc::channel();
        let press = |app: &mut App, code, modifiers| {
            app.handle_key(KeyEvent::new(code, modifiers), &tx);
        };
        let undo = KeyModifiers::CONTROL;
        let redo = KeyModifiers::CONTROL | KeyModifiers::SHIFT;

        for character in " two three".chars() {
            press(&mut app, KeyCode::Char(character), KeyModifiers::NONE);
        }
        press(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
        press(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(app.content, "one two thr");

        press(&mut app, KeyCode::Char('z'), undo);
        assert_eq!(app.content, "one two three");
        press(&mut app, KeyCode::Char('z'), undo);
        assert_eq!(app.content, "one two");
        assert_eq!(app.editor_cursor, "one two".len());
        press(&mut app, KeyCode::Char('z'), undo);
        assert_eq!(app.content, "one");
        assert!(!app.dirty);
        press(&mut app, KeyCode::Char('z'), undo);
        assert_eq!(app.status, "Nothing to undo");

        press(&mut app, KeyCode::Char('z'), redo);
        assert_eq!(app.content, "one two");
        press(&mut app, KeyCode::Char('Z'), redo);
        assert_eq!(app.content, "one two three");
        assert!(app.dirty);

        // A new edit discards the redo history.
        press(&mut app, KeyCode::Char('z'), undo);
        press(&mut app, KeyCode::Left, KeyModifiers::NONE);
        press(&mut app, KeyCode::Char('!'), KeyModifiers::NONE);
        assert_eq!(app.content, "one tw!o");
        press(&mut app, KeyCode::Char('z'), redo);
        assert_eq!(app.status, "Nothing to redo");
        assert_eq!(app.content, "one tw!o");

        // Pastes and selection replacements are separate undo steps.
        app.handle_paste("X");
        app.editor_selection_anchor = Some(0);
        press(&mut app, KeyCode::Char('A'), KeyModifiers::NONE);
        assert_eq!(app.content, "Ao");
        press(&mut app, KeyCode::Char('z'), undo);
        assert_eq!(app.content, "one tw!Xo");
        assert_eq!(app.editor_selection(), Some(0..8));
        press(&mut app, KeyCode::Char('z'), undo);
        assert_eq!(app.content, "one tw!o");

        // Reloading the note clears the history.
        press(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_eq!(app.content, "one");
        press(&mut app, KeyCode::Char('z'), undo);
        assert_eq!(app.content, "one");
    }

    #[test]
    fn tab_and_shift_tab_indent_list_items_and_selected_lines() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });

        for content in ["- ", "- [ ] ", "  * café", "9. item"] {
            app.content = content.into();
            app.persisted_content.clone_from(&app.content);
            app.editor_cursor = content.len();
            app.handle_editor_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
            assert_eq!(app.content, format!("    {content}"));
            assert_eq!(app.editor_cursor, content.len() + 4);
            assert!(app.dirty);
            app.handle_editor_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
            assert_eq!(app.content, content);
            assert_eq!(app.editor_cursor, content.len());
            assert!(!app.dirty);
        }

        for (content, expected) in [
            ("    text", "text"),
            ("  text", "text"),
            ("\ttext", "text"),
            ("text", "text"),
            ("- [ ] ", "- [ ] "),
        ] {
            app.content = content.into();
            app.editor_cursor = content.len();
            app.handle_editor_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT));
            assert_eq!(app.content, expected);
            assert_eq!(app.editor_cursor, expected.len());
        }

        app.content = "one\ntwo\nthree".into();
        app.editor_selection_anchor = Some(0);
        app.editor_cursor = 8;
        app.handle_editor_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.content, "    one\n    two\nthree");
        assert_eq!(app.editor_selection(), Some(4..16));
        app.handle_editor_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        assert_eq!(app.content, "one\ntwo\nthree");
        assert_eq!(app.editor_selection(), Some(0..8));

        app.editor_selection_anchor = None;
        app.editor_cursor = 1;
        app.handle_editor_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.content, "o    ne\ntwo\nthree");
    }

    #[test]
    fn enter_continues_list_items_with_their_indent() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });

        for (content, expected) in [
            ("- item", "- item\n- "),
            ("    * nested", "    * nested\n    * "),
            ("9. item", "9. item\n10. "),
            ("  - [x] done", "  - [x] done\n  - [ ] "),
        ] {
            app.content = content.into();
            app.persisted_content.clone_from(&app.content);
            app.editor_cursor = app.content.len();

            app.handle_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

            assert_eq!(app.content, expected);
            assert_eq!(app.editor_cursor, expected.len());
            assert!(app.dirty);
        }
    }

    #[test]
    fn enter_creates_list_items_before_existing_items() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });

        for (line, prefix, text_start) in [
            ("- café", "- ", 2),
            ("    * nested", "    * ", 6),
            ("+ item", "+ ", 2),
            ("9. item", "9. ", 3),
            ("  - [x] done", "  - [ ] ", 8),
            ("\t- [ ] todo", "\t- [ ] ", 7),
        ] {
            for before in ["", "previous\n"] {
                for offset in [0, text_start] {
                    app.content = format!("{before}{line}\nnext");
                    app.persisted_content.clone_from(&app.content);
                    app.editor_cursor = before.len() + offset;
                    app.editor_selection_anchor = None;

                    app.handle_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

                    assert_eq!(app.content, format!("{before}{prefix}\n{line}\nnext"));
                    assert_eq!(app.editor_cursor, before.len() + prefix.len());
                    assert!(app.dirty);
                    app.handle_editor_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
                    assert_eq!(app.content, format!("{before}{prefix}a\n{line}\nnext"));
                }
            }
        }

        // A selection still gets replaced, and ordinary text gets a plain newline.
        for (content, cursor, anchor, expected) in [
            ("- item", 2, Some(0), "\nitem"),
            ("plain text", 0, None, "\nplain text"),
            ("- item", 4, None, "- it\nem"),
        ] {
            app.content = content.into();
            app.editor_cursor = cursor;
            app.editor_selection_anchor = anchor;
            app.handle_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            assert_eq!(app.content, expected);
        }
    }

    #[test]
    fn enter_removes_empty_list_markers() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });

        for content in ["- ", "  3. ", "\t- [ ] "] {
            app.content = content.into();
            app.persisted_content.clone_from(&app.content);
            app.editor_cursor = app.content.len();

            app.handle_editor_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

            assert_eq!(app.content, "");
            assert_eq!(app.editor_cursor, 0);
            assert!(app.dirty);
        }
    }

    #[test]
    fn shift_arrows_select_multiline_text_in_the_editor() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = "one\ntwo\nthree".into();
        app.editor_cursor = 1;

        app.handle_editor_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
        app.handle_editor_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));

        assert_eq!(app.editor_selection(), Some(1..9));
        assert_eq!(&app.content[app.editor_selection().unwrap()], "ne\ntwo\nt");
    }

    #[test]
    fn editor_input_and_paste_replace_the_selection() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = "alpha\nbeta".into();
        app.persisted_content.clone_from(&app.content);
        app.editor_cursor = 0;
        app.editor_selection_anchor = Some(10);

        app.handle_editor_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(app.content, "x");
        assert_eq!(app.editor_cursor, 1);

        app.clipboard.set_text("first\nsecond".into());
        app.handle_editor_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL));
        assert_eq!(app.content, "xfirst\nsecond");
        assert!(app.dirty);
    }

    #[test]
    fn shortcut_and_terminal_pastes_create_page_title_links_and_replace_selections() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
            thread,
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/page", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for body in [
                "<title>Page &amp; title</title>",
                "<title>Page &amp; title</title>",
                "<p>No title</p>",
                "<title>Terminal &amp; title</title>",
                "<p>No title</p>",
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        for (character, modifiers, title) in [
            (
                'v',
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
                "Page & title",
            ),
            (
                'V',
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
                "Page & title",
            ),
            ('V', KeyModifiers::CONTROL, url.as_str()),
        ] {
            app.content = "before selected after".into();
            app.persisted_content.clone_from(&app.content);
            app.editor_selection_anchor = Some(7);
            app.editor_cursor = 15;
            app.clipboard.set_text(url.clone());
            app.handle_editor_key(KeyEvent::new(KeyCode::Char(character), modifiers));
            let link = format!("[{title}]({url})");
            assert_eq!(app.content, format!("before {link} after"));
            assert_eq!(app.editor_cursor, 7 + link.len());
            assert_eq!(app.editor_selection_anchor, None);
            assert!(app.dirty);
        }
        assert!(app.status.starts_with("Pasted link using URL as title:"));
        app.editing = true;
        // Terminal paste uses the event payload, not the application's clipboard.
        app.clipboard.set_text("unrelated clipboard text".into());
        for title in ["Terminal & title", url.as_str()] {
            app.content = "before selected after".into();
            app.persisted_content.clone_from(&app.content);
            app.editor_selection_anchor = Some(7);
            app.editor_cursor = 15;
            app.handle_paste(&format!(" {url}\r\n"));
            let link = format!("[{title}]({url})");
            assert_eq!(app.content, format!("before {link} after"));
            assert_eq!(app.editor_cursor, 7 + link.len());
            assert_eq!(app.editor_selection_anchor, None);
            assert!(app.dirty);
        }
        assert!(app.status.starts_with("Pasted link using URL as title:"));
        server.join().unwrap();

        app.content.clear();
        app.editor_cursor = 0;
        app.handle_paste(&format!("{url}\r\nplain text"));
        assert_eq!(app.content, format!("{url}\nplain text"));
        app.editing = false;
        app.handle_paste("ignored outside the editor");
        assert_eq!(app.content, format!("{url}\nplain text"));

        app.content.clear();
        app.editor_cursor = 0;
        app.clipboard.set_text(url.clone());
        app.handle_editor_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL));
        assert_eq!(app.content, url);

        app.content.clear();
        app.editor_cursor = 0;
        app.clipboard.set_text("plain text".into());
        app.handle_editor_key(KeyEvent::new(
            KeyCode::Char('v'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
        assert_eq!(app.content, "plain text");
    }

    #[test]
    fn control_x_cuts_an_editor_selection_to_the_clipboard() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = "first\nsecond".into();
        app.persisted_content.clone_from(&app.content);
        app.editor_cursor = 2;
        app.editor_selection_anchor = Some(8);

        app.handle_editor_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));

        assert_eq!(app.content, "ficond");
        assert_eq!(app.editor_cursor, 2);
        assert!(app.editor_selection().is_none());
        assert!(app.dirty);

        app.editor_cursor = app.content.len();
        app.handle_editor_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL));
        assert_eq!(app.content, "ficondrst\nse");
    }

    #[test]
    fn viewer_selection_copies_without_quitting() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = "first\nsecond".into();
        app.pane = Pane::Viewer;
        app.viewer_cursor = 2;
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT), &scan_tx);
        assert_eq!(app.viewer_selection(), Some(2..8));
        app.handle_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &scan_tx,
        );
        app.editing = true;
        app.editor_cursor = app.content.len();
        app.handle_editor_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL));

        assert!(!app.should_quit);
        assert_eq!(app.content, "first\nsecondrst\nse");
    }

    #[test]
    fn creates_a_timestamped_note_and_opens_it_for_editing() {
        let root = tempfile::tempdir().unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });

        app.create_note();

        let relative = app.current_note.as_ref().unwrap();
        let filename = relative.file_name().unwrap().to_string_lossy();
        assert!(filename.starts_with("Note "));
        assert!(filename.ends_with(".md"));
        assert_eq!(
            app.content,
            fs::read_to_string(root.path().join(relative)).unwrap()
        );
        assert!(app.content.starts_with("# Note "));
        assert!(app.content.ends_with("\n\n"));
        assert!(app.editing);
        assert_eq!(app.pane, Pane::Viewer);
    }

    #[test]
    fn creates_a_note_in_the_active_subfolder() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("work")).unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.folder_filter = FolderFilter::Directory("work".into());
        app.apply_search();
        app.loading = true;
        app.scan_generation = 4;

        app.create_note();

        let relative = app.current_note.as_ref().unwrap();
        assert_eq!(relative.parent(), Some(Path::new("work")));
        assert!(root.path().join(relative).is_file());
        assert_eq!(app.notes.len(), 1);
        assert!(!app.loading);
        assert_eq!(app.scan_generation, 5);

        app.content = "# Renamed\n".into();
        app.mark_dirty();
        app.save_note();
        assert_eq!(
            app.current_note.as_deref(),
            Some(Path::new("work/Renamed.md"))
        );
        assert_eq!(app.notes.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_to_create_in_a_subfolder_replaced_by_a_symlink() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("work")).unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.folder_filter = FolderFilter::Directory("work".into());
        fs::remove_dir(root.path().join("work")).unwrap();
        symlink(outside.path(), root.path().join("work")).unwrap();

        app.create_note();

        assert!(app.current_note.is_none());
        assert!(app.status.contains("unsafe note subfolder"));
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn opening_a_link_reveals_the_target_subfolder() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("work")).unwrap();
        fs::write(root.path().join("Source.md"), "source").unwrap();
        fs::write(root.path().join("work/Target.md"), "target").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::Alphabetical { descending: false },
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.selected_note = app
            .notes
            .iter()
            .position(|note| note.relative_path == Path::new("Source.md"))
            .unwrap();
        app.load_selected_note();

        app.open_note_link(&NoteLinkTarget::Wiki("/work/Target".into()));

        assert_eq!(app.folder_filter, FolderFilter::Directory("work".into()));
        assert_eq!(app.notes.len(), 1);
        assert_eq!(
            app.current_note.as_deref(),
            Some(Path::new("work/Target.md"))
        );
    }

    #[test]
    fn automatic_rename_adds_a_collision_suffix() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("old.md"), "# Old\n").unwrap();
        fs::write(root.path().join("Project.md"), "existing").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.selected_note = app
            .notes
            .iter()
            .position(|note| note.relative_path == Path::new("old.md"))
            .unwrap();
        app.load_selected_note();
        app.content = "# Project\nbody".into();
        app.mark_dirty();

        app.save_note();

        assert_eq!(
            fs::read_to_string(root.path().join("Project 1.md")).unwrap(),
            "# Project\nbody"
        );
        assert_eq!(app.current_note.as_deref(), Some(Path::new("Project 1.md")));
    }

    #[test]
    fn editor_page_keys_move_by_the_viewport_height() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = "zero\none\ntwo\nthree\nfour\nfive".into();
        app.editor_cursor = "zero\non".len();
        app.editor_page_size = 3;

        app.handle_editor_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        assert_eq!(
            &app.content[..app.editor_cursor],
            "zero\none\ntwo\nthree\nfo"
        );

        app.handle_editor_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert_eq!(&app.content[..app.editor_cursor], "zero\non");
    }

    #[test]
    fn editor_control_home_and_end_move_to_note_boundaries() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = "first\nsecond\nthird".into();
        app.editor_cursor = "first\nsec".len();

        app.handle_editor_key(KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL));
        assert_eq!(app.editor_cursor, 0);

        app.handle_editor_key(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL));
        assert_eq!(app.editor_cursor, app.content.len());
    }

    #[test]
    fn control_arrows_move_editor_cursor_by_word() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = "héllo  wörld, foo\nbar".into();
        app.editor_cursor = 0;
        let right = KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL);
        let left = KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL);

        let mut forward = Vec::new();
        for _ in 0..6 {
            app.handle_editor_key(right);
            forward.push(app.editor_cursor);
        }
        let expected = [
            "héllo  ".len(),
            "héllo  wörld".len(),
            "héllo  wörld, ".len(),
            "héllo  wörld, foo\n".len(),
            app.content.len(),
            app.content.len(),
        ];
        assert_eq!(forward, expected);

        let mut backward = Vec::new();
        for _ in 0..6 {
            app.handle_editor_key(left);
            backward.push(app.editor_cursor);
        }
        let expected = [
            "héllo  wörld, foo\n".len(),
            "héllo  wörld, ".len(),
            "héllo  wörld".len(),
            "héllo  ".len(),
            0,
            0,
        ];
        assert_eq!(backward, expected);

        app.handle_editor_key(KeyEvent::new(
            KeyCode::Right,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
        assert_eq!(app.editor_selection(), Some(0.."héllo  ".len()));
        app.handle_editor_key(right);
        assert_eq!(app.editor_selection(), None);
    }

    #[test]
    fn modified_backspace_deletes_words_lines_or_selected_text() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        for (content, cursor, expected, expected_cursor) in [
            ("héllo wörld", "héllo wörld".len(), "héllo ", "héllo ".len()),
            ("one two   ", 10, "one ", 4),
            ("one, two", 4, "one two", 3),
            ("one\ntwo", 4, "two", 0),
            ("one two", 5, "one wo", 4),
            ("cafe\u{301}", "cafe\u{301}".len(), "", 0),
            ("one", 0, "one", 0),
            ("", 0, "", 0),
        ] {
            app.content = content.into();
            app.persisted_content.clone_from(&app.content);
            app.mark_dirty();
            app.editor_cursor = cursor;
            app.editor_selection_anchor = Some(cursor);
            app.handle_editor_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL));
            assert_eq!(app.content, expected, "{content:?} at {cursor}");
            assert_eq!(app.editor_cursor, expected_cursor);
            assert!(app.editor_selection().is_none());
            assert_eq!(app.dirty, content != expected);
        }
        for (content, cursor, expected, expected_cursor) in [
            ("one\ntwo\nthree", 5, "one\nthree", 4),
            ("one\ntwo\nthree", 0, "two\nthree", 0),
            ("one\ntwo\nthree", 3, "two\nthree", 0),
            ("one\ntwo\nthree", 9, "one\ntwo", 7),
            ("one\n", 4, "one", 3),
            ("one\n\nthree", 4, "one\nthree", 4),
            ("héllo", 3, "", 0),
            ("", 0, "", 0),
        ] {
            app.content = content.into();
            app.persisted_content.clone_from(&app.content);
            app.mark_dirty();
            app.editor_cursor = cursor;
            app.editor_selection_anchor = None;
            app.handle_editor_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT));
            assert_eq!(app.content, expected, "{content:?} at {cursor}");
            assert_eq!(app.editor_cursor, expected_cursor);
            assert_eq!(app.editor_selection_anchor, None);
            assert_eq!(app.dirty, content != expected);
        }
        for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            app.content = "one two\nthree".into();
            app.editor_cursor = 2;
            app.editor_selection_anchor = Some(9);
            app.handle_editor_key(KeyEvent::new(KeyCode::Backspace, modifiers));
            assert_eq!(app.content, "onhree");
            assert_eq!(app.editor_cursor, 2);
            assert_eq!(app.editor_selection_anchor, None);
        }
        app.content = "cafe\u{301}".into();
        app.editor_cursor = app.content.len();
        app.handle_editor_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(app.content, "cafe");
        assert_eq!(app.editor_cursor, 4);
    }

    #[test]
    fn external_editing_saves_renamed_note_blocks_conflicts_and_reloads_changes() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("note.md"), "original").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.load_selected_note();
        let (tx, _rx) = mpsc::channel();
        app.handle_key(KeyEvent::new(KeyCode::Char('E'), KeyModifiers::SHIFT), &tx);
        assert!(std::mem::take(&mut app.external_editor_requested));
        app.start_editing();
        app.handle_key(KeyEvent::new(KeyCode::Char('E'), KeyModifiers::SHIFT), &tx);
        assert!(!app.external_editor_requested);
        app.handle_key(
            KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
            &tx,
        );
        assert!(app.external_editor_requested);

        app.content = "# Renamed\nlocal edits".into();
        app.mark_dirty();
        let command = app.prepare_external_editor().unwrap();
        let path = root.path().join("Renamed.md");
        assert_eq!(
            command.get_args().last(),
            Some(path.canonicalize().unwrap().as_os_str())
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), app.content);
        assert!(!app.dirty);

        app.content.push_str(" more local edits");
        app.mark_dirty();
        fs::write(&path, "external edits").unwrap();
        assert!(app.prepare_external_editor().is_none());
        assert!(app.dirty);
        assert!(app.external_conflict);
        assert_eq!(fs::read_to_string(&path).unwrap(), "external edits");

        app.reload_note();
        fs::write(&path, "changed by editor").unwrap();
        app.external_editor_finished(Err(std::io::Error::other("editor failed")));
        assert_eq!(app.content, "changed by editor");
        assert_eq!(app.persisted_content, app.content);
        assert!(!app.dirty);
        assert_eq!(app.all_notes[0].size, app.content.len() as u64);
        assert_eq!(
            &*app.all_notes[0].search_text_lowercase,
            "changed by editor"
        );
        assert!(app.status.contains("editor failed"));
    }

    #[test]
    fn reloads_an_unmodified_note_changed_outside_the_app() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("note.md"), "original").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.notes.push(Note {
            relative_path: "note.md".into(),
            size: 8,
            modified: SystemTime::UNIX_EPOCH,
            search_text_lowercase: "original".into(),
        });
        app.load_selected_note();
        fs::write(root.path().join("note.md"), "external").unwrap();

        app.check_external_change();

        assert_eq!(app.content, "external");
        assert!(!app.external_conflict);
    }

    #[test]
    fn does_not_overwrite_an_external_change_with_dirty_content() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("note.md"), "original").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.notes.push(Note {
            relative_path: "note.md".into(),
            size: 8,
            modified: SystemTime::UNIX_EPOCH,
            search_text_lowercase: "original".into(),
        });
        app.load_selected_note();
        app.content.push_str(" local");
        app.mark_dirty();
        fs::write(root.path().join("note.md"), "external").unwrap();

        app.save_note();

        assert_eq!(
            fs::read_to_string(root.path().join("note.md")).unwrap(),
            "external"
        );
        assert!(app.dirty);
        assert!(app.external_conflict);
    }

    #[test]
    fn maps_mouse_coordinates_to_visible_list_items() {
        let area = Rect::new(10, 5, 20, 6);
        assert_eq!(list_item_at(area, 11, 6, 3, 10), Some(3));
        assert_eq!(list_item_at(area, 11, 9, 3, 10), Some(6));
        assert_eq!(list_item_at(area, 10, 6, 3, 10), None);
        assert_eq!(list_item_at(area, 11, 10, 3, 10), None);
    }

    #[test]
    fn sorts_notes_like_qownnotes() {
        let now = SystemTime::UNIX_EPOCH;
        let mut notes = vec![
            Note {
                relative_path: "zebra.md".into(),
                size: 0,
                modified: now,
                search_text_lowercase: "".into(),
            },
            Note {
                relative_path: "Alpha.md".into(),
                size: 0,
                modified: now + Duration::from_secs(1),
                search_text_lowercase: "".into(),
            },
        ];
        sort_notes(&mut notes, NoteSort::LastModified);
        assert_eq!(notes[0].relative_path, Path::new("Alpha.md"));
        sort_notes(&mut notes, NoteSort::Alphabetical { descending: true });
        assert_eq!(notes[0].relative_path, Path::new("zebra.md"));
    }

    #[test]
    fn control_space_opens_the_note_link_at_the_viewer_cursor() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("Source.md"),
            "See [target](Target.md) now.",
        )
        .unwrap();
        fs::write(root.path().join("Target.md"), "target content").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::Alphabetical { descending: false },
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.selected_note = app
            .notes
            .iter()
            .position(|note| note.relative_path == Path::new("Source.md"))
            .unwrap();
        app.load_selected_note();
        app.pane = Pane::Viewer;
        let mut terminal = Terminal::new(TestBackend::new(90, 10)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let link = app.viewer_links[0].clone();
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.viewer_cursor = link.range.start + 1;
        app.handle_key(
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL),
            &scan_tx,
        );

        assert_eq!(app.current_note.as_deref(), Some(Path::new("Target.md")));
        assert_eq!(app.content, "target content");
        assert_eq!(app.pane, Pane::Viewer);

        // "target content" has no link or checkbox at the cursor
        app.handle_key(
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL),
            &scan_tx,
        );
        assert_eq!(app.status, "No link or checkbox at the cursor");
    }

    #[test]
    fn control_space_prefers_the_link_over_the_checkbox_on_a_task_line() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("Source.md"),
            "- [ ] visit [target](Target.md) today",
        )
        .unwrap();
        fs::write(root.path().join("Target.md"), "target content").unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::Alphabetical { descending: false },
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.selected_note = app
            .notes
            .iter()
            .position(|note| note.relative_path == Path::new("Source.md"))
            .unwrap();
        app.load_selected_note();
        app.pane = Pane::Viewer;
        let mut terminal = Terminal::new(TestBackend::new(90, 10)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let link = app.viewer_links[0].clone();
        let (scan_tx, _scan_rx) = mpsc::channel();

        // Inside the link range the link is opened, not the checkbox toggled.
        app.viewer_cursor = link.range.start + 1;
        app.handle_key(
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL),
            &scan_tx,
        );

        assert_eq!(app.current_note.as_deref(), Some(Path::new("Target.md")));

        // Outside the link range on the same task line the checkbox toggles.
        app.navigate_note_history(-1);
        app.viewer_cursor = app.content.find("today").unwrap();
        app.handle_key(
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL),
            &scan_tx,
        );

        assert_eq!(app.current_note.as_deref(), Some(Path::new("Source.md")));
        assert!(app.content.contains("- [x] visit"));
    }

    #[test]
    fn control_space_toggles_the_checkbox_at_the_viewer_cursor() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("note.md"),
            "# Tasks\n- [ ] pending\n- [-] partial\n- [x] done\nplain [ ] text",
        )
        .unwrap();
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: root.path().into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.scan_finished(0, Ok(scan::scan(root.path()).unwrap()));
        app.pane = Pane::Viewer;
        let (scan_tx, _scan_rx) = mpsc::channel();

        app.viewer_cursor = app.content.find("pending").unwrap();
        app.handle_key(
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL),
            &scan_tx,
        );
        assert!(app.content.contains("- [x] pending"));
        assert!(app.dirty);

        app.viewer_cursor = app.content.find("partial").unwrap();
        app.handle_key(
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL),
            &scan_tx,
        );
        assert!(app.content.contains("- [x] partial"));

        app.viewer_cursor = app.content.find("[x] pending").unwrap() + 1;
        app.handle_key(
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL),
            &scan_tx,
        );
        assert!(app.content.contains("- [ ] pending"));

        app.viewer_cursor = app.content.find("done").unwrap();
        app.handle_key(
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL),
            &scan_tx,
        );
        assert!(app.content.contains("- [ ] done"));

        app.viewer_cursor = app.content.rfind("[ ]").unwrap();
        app.handle_key(
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL),
            &scan_tx,
        );
        assert!(app.content.ends_with("plain [ ] text"));
        assert_eq!(app.status, "No link or checkbox at the cursor");
    }

    #[test]
    fn control_space_toggles_the_checkbox_at_the_editor_cursor() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = "- [ ] task".into();
        app.persisted_content.clone_from(&app.content);
        app.editing = true;
        app.editor_cursor = app.content.len();

        app.handle_editor_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));

        assert_eq!(app.content, "- [x] task");
        assert!(app.dirty);

        app.handle_editor_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));

        assert_eq!(app.content, "- [ ] task");
    }

    #[test]
    fn control_space_navigates_between_footnotes_in_viewer_and_editor() {
        let mut app = App::new(Config {
            note_folders: vec![NoteFolder {
                name: "Notes".into(),
                path: "/notes".into(),
                show_subfolders: true,
            }],
            active_folder: 0,
            note_sort: NoteSort::LastModified,
            save_interval_seconds: 10,
            theme: Theme::default(),
            ignored_subfolder_patterns: Vec::new(),
        });
        app.content = "Text[^source]\n\n[^source]: Explanation".into();
        app.viewer_links = crate::markdown::note_links(&app.content);

        app.viewer_cursor = app.content.find("source").unwrap();
        app.activate_viewer_position();
        assert_eq!(app.viewer_cursor, app.content.rfind("[^source]").unwrap());
        assert!(app.viewer_follow_selection);

        app.editing = true;
        app.editor_cursor = app.content.rfind("source").unwrap();
        app.handle_editor_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        assert_eq!(app.editor_cursor, app.content.find("[^source]").unwrap());
    }
}
