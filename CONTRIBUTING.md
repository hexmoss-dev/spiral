# Contributing

Bugs and ideas go to the [issue tracker](https://github.com/hexmoss-dev/spiral/issues); security
problems do not, see [SECURITY.md](SECURITY.md).

Before a change goes in:

- `just check` and `just test` pass. CI runs both on Fedora 44, with `cargo deny check`, for
  every push and pull request.
- Commit messages follow [Conventional Commits](https://www.conventionalcommits.org/):
  `fix:`, `feat:`, `perf:`, `docs:` and so on, with a subject that says what changed for
  someone using Spiral.
- Every string the user sees is a message of `locale/en-US/spiral.ftl`, and a change that
  adds strings brings their translations along in `locale/<lang>/spiral.ftl` where it can.
- Behavior described in `docs/` changes with the code that implements it.

## Where things are

The repository is a Cargo workspace. The root package, `spiral-core`, holds everything
below; `crates/spiral` builds the three executables of the file manager from it, and
`crates/spiral-desktop` the desktop icons. Its modules are public for those executables,
not as an API for anything else.

Windows are drawn with meridian-toolkit: each part of the interface is a function from the
state to a tree of views, and what the user does comes back as a `Message` that
`update` applies to the state. The compositor draws what the toolkit hands it and decodes
the pictures.

    crates/spiral/src/bin/ the three executables, thin mains around src/programs.rs
    crates/spiral-desktop/ the desktop icons, run inside the same application
    src/ui.rs              the application: its state, every Message, each window's view
    src/ui/state.rs        windows, tabs, panes and the Message enum
    src/ui/views.rs        grid, list and columns, the Computer page
    src/ui/toolbar.rs      path bar, location entry, search bar, tabs
    src/ui/sidebar.rs      the sidebar: places, bookmarks, disks, tags
    src/ui/details.rs      the details panel beside the panes
    src/ui/dialogs.rs      preferences, properties, open with, compress, the questions
    src/ui/preview.rs      the Space preview: sizing, zoom, loading
    src/ui/desktop.rs      the desktop's icons and their placement on each display
    src/ui/jobs.rs         the jobs shown at the bottom of the sidebar
    src/desktop/           what the desktop icons stand on: placement on the grid, the
                           positions kept, Home, trash and drives
    src/drop_ins.rs        entries other programs add to the desktop's menu and the
                           menu of files
    src/folder.rs          reading a folder, the trash, Recent, Favorites or a tag
    src/search.rs          searching names and contents
    src/ops/               jobs: job.rs, manager.rs (queue and undo), walk.rs (copy, move,
                           trash, delete), question.rs (conflicts), archive.rs
    src/disks.rs           disks and mounts: the mount table, UDisks2, fstab
    src/thumbnails.rs      thumbnail lookup, generation and the queue that serves it
    src/sandbox.rs         bubblewrap and the seccomp filter, for everything that reads
                           untrusted files; runs bounded in time
    src/metadata.rs        what files say about themselves, read by the helper in the sandbox;
                           in metadata/ pictures, media, documents, and the wording
    src/terminal.rs        terminal discovery
    src/portal/            the chooser backend: backend.rs (ashpd), chooser_window.rs
    src/dbus/              FileManager1
    src/prefs.rs           settings, kept in TOML files through the toolkit
    src/naming.rs          name validation
    src/tags.rs            color tags: the xattr on the file, the index, the setting
    src/entry.rs           file entries, path inspection, MIME lookup, XDG user folders
    src/format.rs          human-readable names, dates, sizes, permissions, and owners
    src/launch.rs          application lookup, PATH discovery, and program launching
    src/sort.rs            natural sorting and streaming entry merges
    src/lines.rs           the tag index and the favorites in memory, and who watches them

`update` runs on the main loop and never waits on the disk. Reading a folder, walking a
tree, waiting on a sandboxed tool or asking UDisks something goes to a worker through
`blocking::unblock` inside a `meridian_loop::Task`, and the answer comes back as a
message. Beside those workers the only threads are the sandboxed children, the thumbnail
queue's workers, and the D-Bus threads.

Nothing that touches the disk belongs on a path the interface takes often. The answers
that would (which terminals are installed, what the bookmarks file says) are read once and
kept, and forgotten again when something says they have changed.

## Running

    just build-debug     # debug builds of every executable
    just run-portal      # the backend, needs a session bus and xdg-desktop-portal
    just check           # fmt, clippy -D warnings, desktop file and metainfo validation
    just test            # the unit tests
    cargo deny check     # advisories, licenses and sources of the dependencies

`target/debug/spiral [PATH]` runs the file manager in the running session.
`RUST_LOG=spiral_core=debug` turns on the debug log.

The tests of the file operations run real jobs on temporary folders, with their settings
in a temporary folder of their own, starting from the defaults, so what you have chosen
does not change them.

To poke at the backend without xdg-desktop-portal, start it on a private bus and call it
with `busctl`:

    export DBUS_SESSION_BUS_ADDRESS=$(dbus-daemon --session --fork --print-address)
    target/debug/xdg-desktop-portal-spiral &
    busctl --user call org.freedesktop.impl.portal.desktop.spiral \
        /org/freedesktop/portal/desktop org.freedesktop.impl.portal.FileChooser \
        OpenFile 'osssa{sv}' /org/freedesktop/portal/desktop/request/t/1 '' '' 'Test' 0

## A few things to know before changing them

User-visible strings are Fluent messages, asked for by id: `tr!("empty-trash")`, or
`tr!("deleted-name", name = file_name)` with named variables. The English in
`locale/en-US/spiral.ftl` is built into the binaries; each translation is
`locale/<lang>/spiral.ftl`, installed under `share/locale/<lang>/` and read for the languages
the session asks for, with the English for any message it lacks. A message that counts
something picks its plural form by the number even where English would not need it, because
the plural rules of other languages do. `tests/catalogue.rs` checks that every id the sources
ask for is in the English with the variables they give, that the English has nothing unasked,
and that a translation has only the English's messages. A new language is a new folder under
`locale/`. The desktop entries and the metainfo carry their translations in the files
themselves.

Anything that is a tool rather than a library (archives, terminals, thumbnailers) is
discovered in `PATH` at use time and degrades to "not offered" when missing. Child
processes that touch untrusted data go through `sandbox::command`.

The portal backend must own its bus name before it connects to the compositor, see
[docs/integration.md](docs/integration.md).
