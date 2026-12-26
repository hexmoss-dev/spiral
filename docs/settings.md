# Settings

Settings are TOML files in `~/.config/org.hexmoss.Spiral` (`$XDG_CONFIG_HOME`
where it is set), one per group: `general.toml`, `views.toml` and `desktop.toml`. What
windows last looked like is state, in `window.toml` under
`~/.local/state/org.hexmoss.Spiral`. Preferences (Ctrl+,) exposes the settings you
are likely to change; the rest are written by the interface and can be edited by hand:

    # ~/.config/org.hexmoss.Spiral/views.toml
    captions = ["size", "date_modified", "none"]

A key left out has its default. Changes, from Preferences or to the files, apply
immediately to open windows.

| File | Key | Values | Default | In Preferences as |
|---|---|---|---|---|
| general | `size-units` | `decimal`, `binary` | `decimal` | File Sizes |
| general | `click-policy` | `double`, `single` | `double` | Open Items With |
| general | `folders-first` | bool | true | Sort Folders Before Files |
| general | `date-format` | `relative`, `full` | `relative` | Dates |
| general | `show-create-link` | bool | false | Create Link, under Context Menu |
| general | `show-delete-permanently` | bool | false | Delete Permanently, under Context Menu |
| general | `show-open-new-tab`, `show-open-new-window` | bool | false | Open in New Tab, Open in New Window, under Context Menu |
| general | `show-copy-to`, `show-move-to` | bool | false | Copy to…, Move to…, under Context Menu |
| general | `terminal` | executable name or empty | empty | (see [terminal.md](terminal.md)) |
| general | `thumbnails` | `local`, `always`, `never` | `local` | Thumbnails |
| general | `thumbnail-limit` | megabytes | 50 | Maximum Thumbnail Size (MB) |
| general | `recursive-search` | `local`, `always`, `never` | `local` | Search in Subfolders |
| general | `item-counts` | `local`, `always`, `never` | `local` | Count Items in Folders |
| general | `compression-format` | `zip`, `tar.xz`, `tar.zst`, `7z`, `tar.gz` | `zip` | |
| general | `ask-on-drop` | bool | true | Ask on Drag and Drop |
| general | `manage-appimages` | bool | false | AppImage Management |
| general | `item-menu-drop-ins` | desktop filename to bool | empty | Application Actions |
| views | `view-mode` | `grid`, `list`, `columns` | `grid` | |
| views | `sort-key` | `name`, `size`, `type`, `modified` | `name` | |
| views | `sort-reversed` | bool | false | |
| views | `show-hidden` | bool | false | |
| views | `use-tree-view` | bool | false | Expandable Folders in List View |
| views | `use-column-view` | bool | false | Column View |
| views | `remember-view` | bool | true | Remember View Per Folder |
| views | `list-views` | location to view and sort order | empty | |
| views | `guess-view` | bool | true | Open Media Folders in Grid View |
| views | `grid-zoom` | 48 to 256 | 96 | |
| views | `list-zoom` | 16 to 64 | 32 | |
| views | `captions` | three of `size`, `date_modified`, `permissions`, `type`, `mime_type`, `owner`, `group`, `none` | all `none` | |
| views | `visible-columns` | list of `size`, `type`, `modified`, `accessed`, `created`, `owner`, `group`, `permissions`, `star` | size, type, modified, star | List view columns (Visible Columns…) |
| views | `show-root` | bool | true | Show File System, under Sidebar |
| views | `show-favorites` | bool | true | Show Favorites, under Sidebar |
| views | `show-computer` | bool | false | Show Computer Page, under Sidebar |
| views | `show-computer-summary` | bool | true | Computer System Summary, under Sidebar |
| views | `start-location` | `home`, `computer` | `home` | Start New Windows At, under Sidebar |
| views | `use-tags` | bool | false | Color Tags, under Sidebar |
| views | `tags` | list of `"name:color"` | empty | edited from the sidebar and the Tags… dialog |
| views | `hidden-places` | list of location URIs, `uuid:`, `device:` and `section:` entries | empty | edited from the sidebar |
| views | `computer-hidden-places` | list of location URIs, `uuid:` and `device:` entries | empty | edited from the Computer page |
| views | `chooser-view-mode` | `grid`, `list`, `columns` | `list` | |
| views | `chooser-sort-key`, `chooser-sort-reversed` | as `sort-key`, `sort-reversed` | `name`, false | |
| views | `chooser-grid-zoom` | 48 to 256 | 96 | |
| views | `chooser-list-zoom` | 16 to 64 | 32 | |
| desktop | `arrangement` | `grid`, `auto`, `free` | `grid` | Arrangement (Align to Grid, Sorted, Free), on the Desktop page |
| desktop | `sort-key` | `name`, `size`, `type`, `modified` | `name` | |
| desktop | `sort-reversed` | bool | false | |
| desktop | `alignment` | `left`, `right` | `right` | Alignment, on the Desktop page |
| desktop | `icon-size` | 32 to 128 | 64 | Icon Size, on the Desktop page |
| desktop | `icon-spacing` | 0 to 64 | 8 | Icon Spacing, on the Desktop page |
| desktop | `show-captions` | bool | false | Show Captions, on the Desktop page |
| desktop | `show-home`, `show-trash`, `show-drives` | bool | true | Home Folder, Trash, Mounted Drives, on the Desktop page |
| desktop | `main-display` | key of a display, or empty for the top left one | empty | |
| desktop | `every-display` | bool | true | Show on Every Display, on the Desktop page |
| window | `width`, `height` | logical pixels | 1000, 680 | |
| window | `sidebar-visible` | bool | true | |
| window | `details-visible` | bool | false | the details panel |
| window | `split-view` | bool | false | |

Notes on a few of them:

`sidebar-visible`, `details-visible`, `split-view`, `grid-zoom` and `list-zoom` are what a
new window or pane starts with. Toggling a panel or zooming changes the window or pane it
is done in, and saves the result for the next one; windows already open keep theirs.

`remember-view` on means the grid/list switch and the sort order only affect the folder
you are in; they are kept in `list-views`, under the folder's location, as are those of
Favorites and each tag; a tag renamed or removed takes its entry along. Off, the switch
changes `view-mode`, and sorting changes `sort-key` and `sort-reversed`, for every
folder opened from then on; other tabs, panes and windows keep what they show until they
move to another folder. `chooser-view-mode` is the same thing for portal file dialogs,
which never remember per folder.

`use-column-view` off, which is how it starts, leaves the view button and the view menu with
the grid and the list alone, and Ctrl+3 does nothing; a folder or a default remembering the
columns from when it was on opens in the list instead.

`sort-key` and `sort-reversed` are what a folder without an order of its own opens with;
with `remember-view` off, sorting from the view menu writes these two keys.

`start-location` only counts while `show-computer` is on; with the page off, windows start
at Home whatever it says.

`compression-format` is whatever Create Archive was last confirmed with; the dialog starts
there next time, provided the tools for it are still installed.

`ask-on-drop` on asks at every drop of files whether to copy, move or link them; off,
a drop within Spiral moves, one from another app copies, Ctrl copies and Shift moves, and
both held ask.

`manage-appimages` enables opt-in Type 2 AppImage desktop integration in `~/Applications`.
When enabled, Spiral prompts to install or run AppImages opened outside `~/Applications`,
adds Install, Settings, and Uninstall actions to their context menus, writes sanitized
`.desktop` entries under `~/.local/share/applications/spiral-appimage-*.desktop` with
extracted PNG icons in `~/.local/share/spiral/appimage-icons/`, keeps them in sync with
the executable bit of files in `~/Applications`, and stores per-AppImage update and launch
settings in `~/.config/org.hexmoss.Spiral/appimages.toml`.

`item-menu-drop-ins` overrides whether installed file context-menu entries (from
`spiral/item-menu/`) appear in the menu, keyed by `.desktop` filename. Entries without an
override follow their own default: enabled unless the entry sets
`X-Spiral-DefaultDisabled=true`.

`tags` holds every tag, seven at most, as a name and a color, the color one of `red`,
`orange`, `yellow`, `green`, `blue`, `purple`, `gray` or a `#rrggbb` of your own. Empty, which is how it starts, stands
for the seven colors named after themselves in the interface language.

`local` for thumbnails and item counts means files on the local disk only; network
mounts are skipped because reading every file on a share can take a while.
`thumbnail-limit` is the largest picture worth decoding for a thumbnail; video and sound
are not weighed by it, and a thumbnail that already exists is shown whatever the size of
the file.

The `desktop` group belongs to the desktop icons, described in [desktop.md](desktop.md).

`captions` are the lines under grid icons, top to bottom. `size` becomes an item count on
folders when `item-counts` allows it.

Outside these files, Spiral keeps bookmarks in `~/.config/gtk-3.0/bookmarks`, favorites in
`~/.local/share/spiral/starred`, the index of tagged files in `~/.local/share/spiral/tags`,
the tags themselves in the `user.xdg.tags` extended attribute of each file, a folder's
custom icon in its `user.spiral.icon` extended attribute, where the desktop icons were left
in `~/.local/state/spiral/desktop-positions`, and the display each is on in
`~/.local/state/spiral/desktop-displays`.
