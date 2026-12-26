# Portal and D-Bus integration

## File chooser portal

`xdg-desktop-portal-spiral` implements `org.freedesktop.impl.portal.FileChooser`. Once
`portals.conf` prefers it (`just setup-portal`, see [installing.md](installing.md)),
applications that go through the portal for file dialogs, which is GTK 4 apps under a
portal, Flatpaks, browsers, Qt with the xdg platform theme
(which `just setup-portal` turns on for the next login), get Spiral's dialog.

The dialog is a trimmed file manager window: sidebar, path bar, the same views, and a
bottom bar with the filter dropdown, the name entry in save mode, a button for the
application's extra options, and the accept button. Narrow, the sidebar goes over the
folders, the name entry gets a line of its own and the back and forward buttons move down
beside the filters. Trash, delete, cut and paste, rename
and drag and drop are off, and so are Open With, new tabs and emptying the trash. New
Folder is there in save mode and when a folder is being asked for. The sidebar has the
places, less the trash, the bookmarks and the disks, and the tags only when opening: a tag
lists files from anywhere, and is nowhere to save one. With the Computer page turned on, it
is in the sidebar too; the accept button waits until a disk on it is opened.
Opening a file accepts; pressing Open with a folder selected enters it; Esc cancels. Where
one file is asked for, only one can be selected. A file typed into the location bar is
opened, or in save mode proposed as the name in its folder. A name in save mode that is a
folder's goes into that folder, and a path typed there is saved to. Saving several files
goes into the folder selected, or the one shown, and asks before replacing any. The keys of the file manager that a dialog has a use for are there: Ctrl+L, or a
click on the current folder in the path bar, types a location; Ctrl+R and F5 read the
folder again; Ctrl+S selects the items matching a pattern; Ctrl+H, or the item under the
view options button, shows hidden files; Ctrl++, Ctrl+- and Ctrl+0, Ctrl and the wheel, or
the buttons at the top of that menu change the size of the icons.

The dialog remembers how it was left, in keys of its own: `chooser-view-mode` (list by
default) for the view, `chooser-grid-zoom` and `chooser-list-zoom` for the size of the
icons, and `chooser-sort-key` with `chooser-sort-reversed` for the order, which the
header's view options button sets. Nothing it is given changes the file manager's own
view or order, and folders are not remembered one by one as they are there. Hidden files
are the one thing shared: the dialog shows them when `show-hidden` says so, and turning
them on here turns them on in the file manager's windows too.

The search button, or Ctrl+F, or simply typing, searches the folder on screen and, as the
"Search in Subfolders" preference has it, the folders below it; the list view says where
each result lives. Leaving the folder ends the search.

Honored request options: title, accept label, modal, multiple, directory, filters and
current filter (glob and MIME), choices (combos become dropdowns, booleans check boxes),
current name, current file and current folder for saving, and the file list for
SaveFiles. A current filter that is not in the list is offered after it. Of a current name
with folders in it, only the last part is proposed, so what is saved goes where the
dialog shows; a path the user types is still followed. Saving over an
existing file asks first. The reply carries the URIs, the selected filter and the choice
values.

xdg-desktop-portal passes on `file://` URIs only and drops any other. A share is a folder
the system has mounted, so a file on one goes back as its path like any other.

The dialog is made transient for the caller when the request has a Wayland handle, via
xdg-foreign. Without that the compositor sees an independent window, and so it does for a
caller on X11: a Wayland window cannot be made the child of another program's X11 window.

### Why the backend starts the way it does

xdg-desktop-portal activates a backend and then blocks until the backend owns its bus name.
So the backend takes `org.freedesktop.impl.portal.desktop.spiral` first, on a thread of its
own, and connects to the compositor only once the name is owned: anything it did before
that which asked the portal, as a sandboxed program reading its settings through
`org.freedesktop.portal.Settings` does, would wait on the portal while the portal waits on
the backend. Keep that order if you touch `portal()` in `src/programs.rs`.

### Checking

    busctl --user list | grep portal.desktop.spiral

should show the name after any application has opened a file dialog, and
`journalctl --user -u xdg-desktop-portal -b` shows which backend was picked for
FileChooser. You can call the backend directly, bypassing xdg-desktop-portal:

    gdbus call --session --dest org.freedesktop.impl.portal.desktop.spiral \
        --object-path /org/freedesktop/portal/desktop \
        --method org.freedesktop.impl.portal.FileChooser.OpenFile \
        /org/freedesktop/portal/desktop/request/t/1 '' '' 'Pick a file' '{}'

No dialog at all usually means `WAYLAND_DISPLAY` is missing from the D-Bus activation
environment, or the portal file is not where xdg-desktop-portal looks. A stale backend
after an update: `pkill -f xdg-desktop-portal-spiral`.

## Menu entries of other programs

Programs add entries to the menu of files with desktop entry files in
`spiral/item-menu/` under the data directories, found, hidden and left out as those of the
desktop's menu are (see [desktop.md](desktop.md)). An entry is offered when every file
selected is of a type its `MimeType` names, or of any type when it names none. One whose
`Exec` takes a single file (`%f`, `%u`) is offered for one file at a time, one that takes a
list (`%F`, `%U`) for any number. The entries come in a section of their own, below
Compress, and choosing one runs its `Exec` with the files selected. The file chooser
offers none.

    [Desktop Entry]
    Type=Application
    Name=Set as Wallpaper
    Exec=example-settings --set-wallpaper %f
    TryExec=example-settings
    MimeType=image/*;

An entry with `X-Spiral-DefaultDisabled=true` stays hidden until enabled under Application
Actions in Preferences. Entries without that key are enabled by default and can be turned
off in the same section, with per-entry overrides stored in `item-menu-drop-ins` in
`general.toml`.

Entries that share an `X-Spiral-Submenu` value are grouped into a single submenu in the
file context menu; localized variants (`X-Spiral-Submenu[uk]`, `X-Spiral-Submenu[ru]`)
supply the displayed submenu title, and the unlocalized value is the grouping key. An
integer `X-Spiral-Order` key (default `0`) orders entries before sorting ties by filename.

## org.freedesktop.FileManager1

Spiral owns `org.freedesktop.FileManager1` while running and is D-Bus activatable for it
(`spiral --service`), so browsers and chat clients can "Show in folder".
`ShowFolders` opens a window with a tab per folder, `ShowItems` a window per parent folder
with the files selected, `ShowItemProperties` the Properties dialog. The startup id is
ignored. Local files, shares the system has mounted, the trash, recent files,
`computer:///`, and remote URIs handled by `spiral-vfsd` are shown for `ShowFolders`,
while `ShowItems` and `ShowItemProperties` operate on local paths. Started by D-Bus for a
call, Spiral shows nothing but the window that call asks for, and ends when that window
closes.

The service file is installed as `org.hexmoss.Spiral.FileManager1.service`, so it
sits beside the one another file manager installs for the same name instead of replacing
it. With both installed, which of them D-Bus starts is not defined; whichever is already
running answers.

The method handlers hand each call to the main loop and reply at once; the window opens
afterwards. The caller is usually xdg-desktop-portal answering a browser's
`OpenURI.OpenDirectory`, and it waits for the reply: held until the window was up, it would
hold up the browser too, which past D-Bus's timeout opens the folder itself, without the
file selected.

    gdbus call --session --dest org.freedesktop.FileManager1 \
        --object-path /org/freedesktop/FileManager1 \
        --method org.freedesktop.FileManager1.ShowItems "['file:///etc/hosts']" ""

The application name on the bus is `org.hexmoss.Spiral`; a second `spiral` forwards
its command line to the first, which opens the windows (or quits, for `-q`).
