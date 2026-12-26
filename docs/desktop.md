# Desktop icons

`spiral-desktop` shows the files of the desktop folder (`XDG_DESKTOP_DIR`, `~/Desktop`
unless it is set otherwise, made when it is missing) as icons on the wallpaper, with the
home folder, the trash and mounted drives beside them. It is the same view as the file
manager's grid, spread over the screen, so selecting, renaming, dragging, the context
menus and the keys all work as they do in a Spiral window.

## Running it

The session starts `spiral-desktop` and keeps it running; it opens no window of its own
and exits only when the session ends. Only one runs at a time: a second start leaves the
first in place. It needs a Wayland compositor with `wlr-layer-shell`, on which it takes
the bottom layer of each display, under the windows and inside the room panels and docks
keep for themselves. When "AppImage Management" is enabled in Preferences, `spiral-desktop`
also watches `~/Applications` with `inotify` to create, refresh, or remove managed desktop
entries whenever executable Type 2 AppImages change, and checks AppImages with
per-application auto-update enabled once every 24 hours over unmetered networks, applying
verified HTTPS updates and posting a desktop notification.

## Using it

Items open as they do in Spiral, with one click or two as `click-policy` says; a folder
opens in a Spiral window. Dragging icons moves them, and dropping files from another
window moves or copies them into the desktop folder, as dropping onto a folder does. A
drag over the empty desktop selects the icons it touches. Ctrl or Shift and a click add an
icon to the selection or take it out; the icons stand where they were put, in no order a
range could follow. Home, the trash and the drives are selected, dragged and opened with
the files, and Select All takes them too; they move only between desktops. A right
click on something selected keeps the selection: with files in it the menu is theirs,
and its Open opens the places as well; a place alone has its own menu. The arrow keys move
between icons by where they stand on the screen, Shift with them adds to the selection,
Enter opens, F2 renames, Escape clears the selection, and typing a name jumps to it. The
keyboard goes to the desktop once it is clicked. While tags are on, the menu of files has
the tags' colors to put on them, and a tagged file shows its tag's color dot beside its icon.

Space previews the selected file, as in a Spiral window. Over the desktop the preview is a
window of its own, one that can be made larger by hand; where it opens, and whether it
keeps its middle as it is resized, is up to the compositor.

The menu of the empty desktop has New Folder and the rest of Spiral's new items, Paste,
Select All, Arrange Icons, Sort By, Open in Terminal when a terminal is found, and Desktop
Settings…, which opens the Desktop page of Spiral's Preferences. Unless the icons are
lined up in the sort order already, Sort Now lines them up once, and they stay where that
puts them. Home, the trash and the drives have menus of their own: Open, Empty Trash, and
Unmount or Eject for a drive the user can take out, which asks about the files in its
trash first, as the sidebar does. A drive the system mounted is only opened from there.
They are not files of the folder, so nothing done to the files reaches them.

The desktop asks for the name of a new folder or document on a card in a window of its
own, with Cancel beside Create. Its menus, toasts and the tooltips that show a shortened name in
full follow the desktop shell's glass and tint settings.

## Arranging

`arrangement` in `desktop.toml` picks one of three:

- `grid`: each icon stays in the cell of the grid it was dropped in. A new file takes
  the first free cell, down the first column, then the next.
- `auto`: the icons are lined up in the order of `sort-key` and
  `sort-reversed`, and dragging one changes nothing.
- `free`: each icon stays where it was dropped.

The first column is at the right edge, or at the left with `alignment` set to
`left`; changing it moves every icon over to the other side, as far from it as it was
from this one. `icon-size` and `icon-spacing` set the least size of the
cells, as do the captions under the names when `show-captions` is on: the same
captions as the file manager's grid, chosen with `captions`. Home, the trash and the drives
have them too, with what the trash holds and the room left on a drive for the size. The
cells that fit share out the room left over, so the last column and row are as far from
their edges as the first. A name takes two lines at most, shortened in the middle past
that.

Icons glide to a new place when the arrangement, the sort, the alignment or the size of
the cells moves them. A drag leaves the icons where they are and carries their images
above the windows, in their layout while over the desktop; dropped there, the icons glide
from where the drag showed them into their cells. Carried over a window the images gather
into a pile under the pointer, as in the grid, with how many files there are on it, and
spread out again on the way back. The places, which go nowhere else, leave the drag and the
selection there, unless another display has a desktop they may be going to. Files moved into a window leave the desktop once they have gone. With
reduced motion the images and icons are put where they go at once.

Where the icons were left is kept in `$XDG_STATE_HOME/spiral/desktop-positions`
(`~/.local/state/spiral/desktop-positions`), in cells from the corner they start at, so
they keep their cells as the icons change size, for each display and each of its sizes on
its own. The layout kept before each display had its own belongs to the main display.
Panels and docks coming and going over a display, as they do
while a session starts, move the icons with the desktop but leave their layout as it was. A
display of a size not seen before starts from the layout of the nearest size kept, scaled to
fit.
Removing the file puts every icon back in order.

## Several displays

Each display has a desktop of its own, and each file of the desktop folder is on one of
them. A new file goes to the main display, chosen with `main-display` (Main
Display in Preferences, shown while more than one display is connected); until one is
chosen, the main display is the one at the top left of the layout. When the main display
has no free cell left, a new file goes to the next display with room, from left to right,
then top to bottom. Home, the trash and the drives start on the main display too. Icons
dragged from one display's desktop to another's, files and places alike, move there, to
where they were dropped, one under the other.

A display is known again by its make and model, so its icons follow it into another port;
two of the same model are told apart by their ports. While a display is unplugged, its
icons are shown on the main display, in free cells, and go back to their own display and
places once it is plugged in again. One moved on the main display meanwhile stays where
it was put. With `every-display` off (Show on Every Display), only the main
display has a desktop, and the icons of the others are shown there in the same way.

Which display each icon is on, and the displays seen so far, are kept in
`$XDG_STATE_HOME/spiral/desktop-displays`. Selecting, the keyboard, Select All and Sort
Now act on the desktop of one display; the settings are the same for all of them.

## Menu entries of other programs

Programs add entries to the menu of the empty desktop with desktop entry files in
`spiral/desktop-menu/` under the data directories: `~/.local/share/spiral/desktop-menu/`,
then each directory of `XDG_DATA_DIRS`, such as `/usr/share/spiral/desktop-menu/`. A file
hides one of the same name further down that list, so a user can replace or hide an entry
of the system's. Entries are shown in the order of their file names, below the ones of
Spiral, with their `Name`, and choosing one runs its `Exec`.

    [Desktop Entry]
    Type=Application
    Name=Change Background…
    Exec=example-settings background
    TryExec=example-settings

An entry is left out when the program in its `TryExec` is not installed, when it has
`Hidden=true` or `NoDisplay=true`, or when `OnlyShowIn` and `NotShowIn` keep it from the
desktops named in `XDG_CURRENT_DESKTOP`.
