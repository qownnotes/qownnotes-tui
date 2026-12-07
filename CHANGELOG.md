# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.4.0] - 2026-12-07

### Added

- Create folders and nested subfolders with `N`, or create and register a
  separate TUI note root with `Alt-n`
  ([#4](https://github.com/qownnotes/qownnotes-tui/issues/4)).

## [1.3.4] - 2026-11-09

### Changed

- Raise the minimum supported Rust version from 1.88 to 1.89 for the updated
  SQLite dependency.

### Security

- Update `rusqlite` and bundled SQLite to address RUSTSEC-2026-0459
  (CVE-2026-119375), preventing memory disclosure from crafted database/WAL files.
- Update Ratatui and its `lru` dependency to address RUSTSEC-2026-0002 and
  RUSTSEC-2026-0253 and remove the unmaintained `paste` dependency.

### Fixed

- Replace the yanked `clipboard-win` release with a current patch release.

## [1.3.3] - 2026-11-09

### Fixed

- Declare SQLite and pkg-config build dependencies so the Nix package links
  successfully with current nixpkgs Rust build hooks.

## [1.3.2] - 2026-10-23

### Security

- Update `rustls`, `rustls-webpki`, and `webpki-roots` to address six security
  advisories in the HTTPS dependencies.

## [1.3.1] - 2026-10-23

### Fixed

- Prevent Windows-style line endings and embedded ASCII control characters from
  disrupting viewer/editor rendering and leaving text from previous notes visible
  ([#3](https://github.com/qownnotes/qownnotes-tui/issues/3)).

## [1.3.0] - 2026-10-05

### Added

- Open the current note in an external editor with `E` or `Ctrl-e`, using
  `$VISUAL`, `$EDITOR`, or `vi`, saving local edits before launch and reloading
  the note after the editor exits ([#2](https://github.com/qownnotes/qownnotes-tui/issues/2)).
- Undo and redo edits in the note editor with `Ctrl-z` and `Ctrl-Shift-Z`
  (or `Ctrl-y`). Typed words and consecutive deletions are undone together,
  and the history is cleared when another note is loaded or the note is
  reloaded from disk.

## [1.2.0] - 2026-10-05

### Added

- Pressing Enter at the start of a Markdown list item or just after its marker
  creates an empty item before it, preserving indentation and checklist style.

### Changed

- Pressing Down on the last line moves the cursor to the end of the note in
  view and edit modes, including Shift-Down selection.
- Pressing Up on the first line moves the cursor to the start of the note in
  view and edit modes, including Shift-Up selection.

## [1.1.1] - 2026-10-04

### Fixed

- Convert single-URL terminal pastes into Markdown links with fetched page titles,
  so `Ctrl-Shift-V` works when the terminal handles the paste shortcut itself.

## [1.1.0] - 2026-10-03

### Added

- Editor indentation with `Tab` and un-indentation with `Shift-Tab`, including
  Markdown list/checklist items and selected lines.
- Paste clipboard URLs as Markdown links with fetched page titles using
  `Ctrl-Shift-V`, falling back to the URL when the title is unavailable.
- Delete words with `Ctrl-Backspace` and whole lines with `Alt-Backspace` in
  the editor; either shortcut deletes selected text when a selection is active.

### Changed

- Raised the minimum supported Rust version from 1.85 to 1.88 and removed
  compiler-compatibility pins for the HTML parser and note scanner dependencies.

## [1.0.0] - 2026-09-28

### Added

- Word-wise cursor movement in the viewer and editor with `Ctrl-Left` and
  `Ctrl-Right`, including selection with `Ctrl-Shift-Left` and
  `Ctrl-Shift-Right`.

### Fixed

- Allowed typing `/` in the editor instead of opening in-note search; use
  `Ctrl-f` to search while editing.

## [0.9.0] - 2026-09-21

### Added

- Automatic continuation of Markdown lists and checklists when pressing Enter in
  the editor, with empty items ending the list.
- Soft wrapping in the note editor, including cursor tracking and mouse selection
  across wrapped rows.
- In-note text search in the viewer and editor with `/` or `Ctrl-f`, match
  navigation with `F3` and `Shift-F3`, and automatic reuse of note-list searches.

### Fixed

- Allowed Up and Down to navigate filtered note results while entering a search.
- Prevented non-ASCII indentation from causing a panic while detecting Markdown
  footnote definitions.

## [0.8.0] - 2026-08-27

### Added

- Numeric and named Markdown footnotes, with link styling and navigation between
  references and definitions in the viewer and editor.

## [0.7.0] - 2026-08-25

### Added

- Expandable note subfolders in the folder pane, with direct-folder filtering,
  mouse and keyboard expansion, and new-note creation in the active subfolder;
  availability follows the QOwnNotes note folder's `show_subfolders` setting,
  and directories matching its `ignoreNoteSubFolders` regular expressions are excluded
  ([#1](https://github.com/qownnotes/qownnotes-tui/issues/1)).

### Fixed

- `PageUp` and `PageDown` now move the viewer cursor while scrolling and no
  longer reset the viewport to its previous position.

## [0.6.0] - 2026-08-16

### Added

- A `--session` option to use a separate QOwnNotes settings and database
  context, matching QOwnNotes' `--session` argument; the `nix-run` and
  `nix-build-run` Just recipes now use the `test` session by default.
- `Ctrl-Space` opens the link at the viewer cursor or toggles the checkbox at
  the cursor in the viewer and editor.
- Entering edit mode from the viewer keeps the cursor position and selection,
  and leaving the editor returns the cursor position to the viewer.

### Changed

- Relicensed under GPL-3.0-only; the `LICENSE` file now contains the complete
  license text.

## [0.5.0] - 2026-08-15

### Added

- Markdown highlighting for angle-bracketed URI autolinks.
- Clickable HTTP and HTTPS links in the viewer, including links that wrap across
  lines.
- Restoration of the last opened note when the application starts.

## [0.4.0] - 2026-08-13

### Added

- Shell completion generation, with Bash, Fish, and Zsh scripts installed by
  the Nix package.
- Clickable relative, legacy `note://`, and wiki-style note links in the viewer,
  including heading navigation for relative Markdown links.
- Back and forward note navigation with `Alt-Left` and `Alt-Right`, preserving
  each history entry's viewer and editor position.
- Multiline text selection in the viewer and editor with `Shift` and the arrow
  keys, plus clipboard cut, copy, and paste with `Ctrl-X`, `Ctrl-C`, and `Ctrl-V`.
- Mouse drag selection in the viewer and editor, including wrapped and scrolled text.
- A visible viewer cursor with arrow-key navigation and `Shift-Arrow` selection.
- Reverse pane focus cycling with `Shift-Tab`.
- `Esc` navigation from the viewer back to the note list.
- Checkbox-list highlighting in the note viewer and editor.
- Setext-style heading highlighting in the note viewer and editor.

## [0.3.0] - 2026-08-12

### Added

- Editing the selected note directly from the note list with `e`.
- Incremental, case-insensitive search across note names and note text with `/`.
- `Esc` clearing a retained note search after leaving search input or editing a note.
- Page and note-boundary cursor navigation while editing notes.
- Timestamped note creation with `n` or `Ctrl-n`, matching QOwnNotes' default
  date/time heading format.
- Automatic filename updates from note headings on save, including sanitization,
  leading-emoji removal, and numeric collision suffixes.
- Confirmed note deletion with platform-trash support and permanent removal as
  a fallback when trashing is unavailable.
- Configurable UI and Markdown colors through `theme.toml`, with defaults that
  follow the terminal's ANSI color palette.
- A Home Manager module for installing the application and generating
  `theme.toml` declaratively.

## [0.2.0] - 2026-08-11

### Added

- In-app multiline note editing from the viewer with `e`.
- Markdown syntax highlighting while editing notes.
- Automatic preview of the first note when a note folder is loaded.
- Persistence of the selected note folder between app launches.
- Automatic note saving with a configurable interval of 10 seconds by default.
- A Settings dialog with a General tab for changing the note save interval.
- Automatic viewer reload when the current note changes outside the app.
- Conflict detection that prevents autosave from overwriting external changes.

## [0.1.0]

### Added

- Read-only terminal browser for QOwnNotes-compatible Markdown folders.
- Automatic discovery of all available note folders configured in QOwnNotes.
- Note-folder selector that starts with the folder currently active in QOwnNotes.
- Notes pane focused by default at startup.
- Recursive background scanning for `md`, `txt`, and `markdown` notes.
- Three-pane desktop layout and single-pane narrow-terminal layout.
- Read-only note viewer with soft wrapping and bounded scrolling.
- Line, page, beginning, and end navigation in the viewer.
- Markdown source highlighting for headings, lists, blockquotes, fenced and inline
  code, links, bold text, and italic text.
- Vertical viewer scrollbar.
- Mouse selection for note folders and notes, plus mouse-wheel scrolling.
- Note-list sorting that follows QOwnNotes' `notesPanelSort` and
  `notesPanelOrder` settings.
- UTF-8 validation and UTF-8 BOM handling.
- CLI, environment-variable, and TOML configuration support for an explicit note
  root.
- Structured logging and panic-safe terminal restoration.
- Nix package, flake, devenv development shell, and `just` build recipes.
- Shared devenv and `just` configuration from `pbek/nix-shared`.
- Cross-platform CI for Linux, macOS, and Windows.

### Fixed

- Rust 1.85 CI builds by pinning `ignore` to its last MSRV-compatible release.
- Dependency-audit CI permissions by running `cargo audit` directly.
- Removed the vulnerable `time` dependency previously pulled in by log rotation.

### Security

- QOwnNotes configuration databases are opened read-only.
- Directory symlinks are not followed while scanning notes.
- Reserved `.git`, `media`, `attachments`, and `trash` directories are excluded
  from note discovery.

[Unreleased]: https://github.com/qownnotes/qownnotes-tui/compare/v1.4.0...HEAD
[1.4.0]: https://github.com/qownnotes/qownnotes-tui/compare/v1.3.4...v1.4.0
[1.3.4]: https://github.com/qownnotes/qownnotes-tui/compare/v1.3.3...v1.3.4
[1.3.3]: https://github.com/qownnotes/qownnotes-tui/compare/v1.3.2...v1.3.3
[1.3.2]: https://github.com/qownnotes/qownnotes-tui/compare/v1.3.1...v1.3.2
[1.3.1]: https://github.com/qownnotes/qownnotes-tui/compare/v1.3.0...v1.3.1
[1.3.0]: https://github.com/qownnotes/qownnotes-tui/compare/v1.2.0...v1.3.0
[1.2.0]: https://github.com/qownnotes/qownnotes-tui/compare/v1.1.1...v1.2.0
[1.1.1]: https://github.com/qownnotes/qownnotes-tui/compare/v1.1.0...v1.1.1
[1.1.0]: https://github.com/qownnotes/qownnotes-tui/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/qownnotes/qownnotes-tui/compare/v0.9.0...v1.0.0
[0.9.0]: https://github.com/qownnotes/qownnotes-tui/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/qownnotes/qownnotes-tui/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/qownnotes/qownnotes-tui/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/qownnotes/qownnotes-tui/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/qownnotes/qownnotes-tui/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/qownnotes/qownnotes-tui/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/qownnotes/qownnotes-tui/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/qownnotes/qownnotes-tui/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/qownnotes/qownnotes-tui/releases/tag/v0.1.0
