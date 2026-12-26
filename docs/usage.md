# Using Spiral

What follows is the parts worth knowing and the places where Spiral does something of its own.

## Windows, tabs, sidebar

Ctrl+T opens a tab at the current folder. A folder's own menu opens it another way: "Open
in Terminal" is there wherever a terminal emulator is installed, and "Open in New Tab",
which opens the selected folders in the background, and "Open in New Window", which gives
each of them a window of its own, are off to begin with and turned on under Menus in
Preferences. Middle-clicking a folder in the view or an entry in the sidebar opens it in a
new tab whatever the menu carries. Alt and a digit goes to that tab, wherever the keyboard
is in the window.
Right-clicking a tab offers moving it left, right or into a window of its own and closing
the other tabs; dragging a tab out of the tab bar also gives it a window. Ctrl+Shift+T
brings back the last closed tab. Ctrl+Shift+O, or "Show All Tabs" in the window menu, shows
every tab of the window as a tile to go to or close, with a button for a new tab; in a narrow
window the tab count beside the location opens it too. The last tab leaving closes the window. Window size is
remembered, tabs are not.

The sidebar lists Home, Desktop, Root, Favorites and Trash, then the XDG user folders and the
bookmarks from `~/.config/gtk-3.0/bookmarks` (the file other programs' file dialogs read
too), then every volume and mount the system knows about, shares on other machines among
them (see [Network locations](#network-locations)), then the tags if they are turned on (see
[Tags](#tags)). Bookmarks can be renamed, removed and
reordered by dragging; drop a folder on the empty area below the list to bookmark it, and
files on Trash to trash them. The Trash entry's own menu empties it. Root is
the top of the filesystem; it and Favorites can each be turned off in Preferences, under
Sidebar. Unmounted volumes mount when activated. Mounted ones the user can unmount get an
eject button, and if a removable drive has files in its trash you are asked whether to
empty it first. A mounted
device met in a folder of its own — under `/run/media`, say — offers "Unmount", or "Eject"
where the drive takes its medium back, in the context menu, and asks about its trash the
same way.

Any entry can be hidden from its menu, and so can the whole group it is in: the places at
the top, the bookmarks, the devices or the tags. A disk is hidden by its UUID,
so a USB stick stays hidden each time it comes back. "Show Hidden Places", in the same menu
or in the menu of the empty space below the entries, shows what is hidden, dimmed, with
"Show" in its menu to bring it back; it lasts until the window closes. Hiding a bookmark
leaves it in the bookmarks file for other programs, and what is hidden is hidden in file
dialogs too.

Below roughly 680 px the sidebar folds away behind a button and the navigation controls
move to a bar at the bottom.

### Computer

Turned on in Preferences, under Sidebar, Computer is the first entry of the sidebar. Its
page, `computer:///`, shows the machine's name, its device name when one is set, with the
distribution's logo, its system, and how much room its disks have left, then one tile per
disk in three groups: This Computer, with the system's own disk first; Removable; and
Network, with the shares the system has mounted. A share
is tagged with its protocol, such as SMB, NFS or SFTP, and a drive rclone mounted with
rclone, which reaches too many services to name one. Each tile has a bar of how full the
disk is, which turns to the warning color past 90%, and the free space under it; a share
that does not say how big it is shows the user and the server instead. Its tooltip says
where the disk is mounted and with which filesystem. A disk the user can unmount has an
eject button, and a spinner stands in for it while the disk is mounted or ejected; one the
system mounted, from fstab without the `user` option, has none. Activating a tile opens it,
mounting it first where it needs to be, and files dropped on one go to the top of that
disk. A tile's menu offers what the disk's entry in the sidebar does. The view button lays the page out as cards or as a
list, a row for each disk, and the page keeps the choice apart from the view of the
folders. Cards are all one width, as many to a line as there is room for and four at
most; in a narrow pane or split view, cards stack into a single full-width column and the
system summary stacks its storage meter below the host row, while the list puts the free
space under each name. The free space is read again whenever the page comes back on screen, when the
window comes back to the front and when a copy or a move ends.

The page hides disks apart from the sidebar: a disk hidden from the sidebar, to keep it
short, is still on the page, and one hidden from the page stays in the sidebar. "Show
Hidden Places" in a tile's menu shows the page's hidden disks dimmed, to bring them back.

As in the sidebar, a disk that fstab mounts outside `/media`, `/run/media` and the home
folder is left out unless its entry has the `x-gvfs-show` option.

The summary at the top can be turned off with "Summary", under the same switch in
Preferences.

Under the same switch, "Start New Windows At" makes Computer the place a window opened
without a location starts: Spiral started without a folder, or Ctrl+N. Folders opened from
other programs still open where they are, and new tabs at the current location. Turned
off, windows start at Home again. File dialogs start where the program asks, or at Home,
whatever the setting.

The page is in the sidebar of file dialogs too, the ones other programs open and Copy to,
Move to and Extract to. There a tile opens its disk, and the dialog's button waits until
a folder is open: a disk's top folder is chosen by opening the disk. The tiles offer what
they do in a window, but for new tabs and files dropped on them.

## Two panes

F3, or "Split View" in the view menu, splits every tab down the middle: two folders side
by side, dragging between them, copying from one to the other. Ctrl+Shift+C copies what is
selected into the folder the other pane shows and Ctrl+Shift+X moves it there, "Copy to
Other Pane" and "Move to Other Pane" in the context menu too; what arrives is selected
there. It stays as you leave it,
for new tabs and windows too. F6 moves between the panes, and so does clicking in one.
The active pane has an accent bar along its bottom edge, and the path bar, the header
buttons and the keyboard all act on that one. Clicking an inactive pane focuses it and
handles the click there. Drag the divider below the toolbar to give a pane more room. A
window too narrow for two panes shows the left one alone and restores the second pane, at
the folder it was showing, when it grows.

## Getting around

The path bar shows breadcrumbs starting at Home, at the mount point, or at the root of
the filesystem. Crumbs are drop targets. Click the last one, or press Ctrl+L, to type a
location instead: an absolute path, `~/something`, or a URI such as `trash:///`,
`starred:///` or `sftp://host/path`. Folder names complete inline as you type; Tab
accepts, Esc goes back to the crumbs. Hidden folders only complete if you typed the dot.
Right-clicking any crumb offers to open that folder in a new tab or window, bookmark it,
copy its location or show its properties; the ⋮ menu has the same for the current folder.

Alt+Up and the arrow beside the history buttons go to the parent folder, with the folder
you came from selected in it, and so does Backspace, except in a folder opened from search
results, where it goes back to the search; Alt+Left and Alt+Right, and the back and forward
buttons of a mouse, go through the history. Going back to a folder above the one you are
in selects the folder you came through, unless something else was selected there. Escape
stops a folder or a search that is still coming in and keeps what has arrived. A folder
stopped that way is a list of what had been read, and stops following what happens in the
folder until F5 reads it again.
## Network locations

Spiral reaches both system-mounted shares (NFS, SMB, sshfs, WebDAV through davfs2, or
rclone) and servers connected directly through its built-in VFS daemons (`smb://`,
`sftp://`, `ssh://`, `dav://`, `davs://`, `mtp://`, and `nfs://`). Open Network in the
sidebar to browse discovered servers and connect to a server address, or type a remote URI
in the location bar. Mounted shares appear under Devices in the sidebar and under Network
in `computer:///`, tagged with their protocol, and support bookmarks, drag and drop,
copying, renaming, search, thumbnails, and item counts.

## Search

Typing with the view focused, or Ctrl+F, starts a search in the toolbar search pill. It
looks through the current folder and, for local folders by default ("Search in Subfolders"
in Preferences), every folder below it; the list view then shows where each result lives.
Floating filter pills at the top of the pane narrow results by type (folders, documents,
images, audio, videos, PDF, text, spreadsheets), by modification date, and by matching file
contents instead of or as well as names; scrolled results pass smoothly behind the pills
and toolbar. Results are ranked by directory depth relative to the searched folder and then
by filename match quality (exact, stem, prefix, word boundary, substring, content) before
applying the active sort order. Content matching reads text files up to 10 MB with nothing indexed ahead of
time, so it is only as fast as the disk. Each tab keeps its own filters; "Open Item
Location" on a result jumps to its folder, and "Open Item Location in New Tab" opens the
folder in a tab behind the results, the item selected in both cases. A folder left while
it showed a search gets the search back, words and filters, when Back or Forward returns
to it, so Back from a result's folder, or Backspace there, is back at the results. The
last search left in a tab comes back with what it had found, in the same order and without
starting over, less anything that has gone since, and one left before it finished carries
on from there; F5 searches again. What was selected when a folder or a search was left is
selected again on the way back.

The first result is selected until you pick another, so Enter in the search box opens it;
Down goes from the search box to the results. Escape or Back while searching ends the
search and stays in the folder, where the result that was selected is selected too, or the
folder in it that holds the result; Backspace takes letters off the words, and ends the
search the same way once none are left. In a file chooser nothing is selected for you,
since what is selected there is the name to save under.

## Views

Grid or list, picked from the dropdown in the header or with Ctrl+1 and Ctrl+2; the button
beside it steps through them. "Column View" in Preferences adds the columns as a third,
on Ctrl+3. The dropdown also has zoom, sort
order, hidden files and the sidebar toggle. Zoom steps are 48, 64, 96, 168 and 256 px in
the grid and 16 to 64 in the list and the columns; Ctrl+wheel works too, and so does a
pinch on a touchscreen or a touchpad, a step for each quarter the fingers move further
apart or closer together. Ctrl+0 puts the view back to the size the preference starts at.

Which view a folder opens in: the one it was last switched to, if "Remember View per Folder"
is on (kept in the `list-views` setting under the folder's location; see
[Settings](settings.md)); otherwise the grid if the folder is mostly images and videos and "Grid View for
Media Folders" is on; otherwise the global default. "Mostly" means at least four files, half
or more of them media, looking at the first 2000 entries. The sort order follows the same
preference: with it on, sorting from the menu or a column header applies to that folder and
is kept in `list-views` with the view; with it off, it changes the default for every folder.
"Sort Order" in Preferences sets that default directly.

A folder opened takes the keyboard with it, so the keys that act on files work as soon as
it is on screen, without a click first.

Files and folders you cannot read or change carry a small lock, and the actions they do
not allow (cut, rename, trash, delete) are grayed out. Symbolic links carry a small arrow.
Folders you are looking at update themselves when something else creates, deletes or
rewrites a file in them.

With "Expandable Folders in List View" on, every folder in the list gets an arrow that
unfolds its contents in place, as deep as you like; the grid never shows children.

The grid can show up to three lines under each name: size or item count, date, permissions,
type, MIME type, owner, group; "Captions…" in the view menu picks them. In the list, "Visible
Columns…" chooses among size, type, modified, accessed, created, owner, group, permissions
and a star column that toggles favorites; the name column always stays, and only name, size,
type and modified sort. The name column takes whatever the others leave, so as a window
narrows the columns are dropped from the right, one after another, rather than the name being
squeezed into an ellipsis; they come back as it widens. A name too long for the column it has
is cut in the middle and shown whole on hover. Type shows the extension — "txt", "tar.gz",
"Folder" — and falls back to the full description, on a tooltip, for names without one. Every
column but the name and the star can be resized by dragging its header edge. In Trash the
list also shows each item's original location and when it was trashed, and sorts by that
date; the order stays with the Trash and leaves other folders alone.

### Columns

The column view is off until "Column View" in Preferences turns it on; with it off the
views are the grid and the list, and a folder that remembers the columns opens in the list.

It draws the path as a strip of lists, one folder per column. The last column is the folder you are in; the columns before it are the
folders that lead there, with the one you came through picked out, and a column appears
past the last one whenever a single folder is selected, showing what it holds. The strip
scrolls sideways and keeps the last column in sight; Shift and the wheel move it by hand,
and a drag held near either end pushes it along, so a column that is off the screen can
still be dropped on.

One click in any column before the last goes there: a folder becomes the folder you are
in, a file makes its folder the one you are in and picks the file out. Left and Right step
out to the parent and into the selected folder. Everything else — the context menus,
renaming, dragging files out, the keys — works in the last column, which is the folder the
header and the file actions act on; dropping files on any other column puts them in the
folder that column lists.

Unlike the grid and the list, the columns stay put as you walk from folder to folder,
since walking is what they are for; a folder that remembers a view of its own is the
exception and takes the strip apart, while "Grid View for Media Folders" never does. Leave
them with the view button or Ctrl+1 and Ctrl+2. A search reaches past the folder you are
in, so it falls back to the list while it runs.

Each column is in the order its own folder opens in: the one it remembers, with "Remember
View per Folder" on, or the default. Sorting sorts the folder you are in, and the columns
without an order of their own when it changes the default. A tag, or the list of every
tag, is a single column: the files in it come from anywhere, so there is no path to draw.

## Selecting, opening, moving things

Double click opens by default; Preferences has a single-click option. Files open in
their default application; "Open With..." lists the alternatives and can change the
default. An application whose desktop entry asks for a terminal is given the one from
Preferences (see [terminal.md](terminal.md)), so a terminal editor works as a default. Rubber-band selection works in both views. A floating selection summary pill in the
bottom-right corner shows what is selected and how big it is. A click on empty space clears the selection and gives the
files the keyboard, so Ctrl+A and the rest of the file keys work right after it. Ctrl+S
asks for a pattern — `*.png`, `file??.txt` — and selects the names in the folder that match
it; Ctrl+Shift+I selects everything the selection leaves out.

Dropping files asks what to do with them: copy, move or link. It always asks, because
nothing in a drop tells a held modifier apart from a plain drag: under Wayland the
compositor settles the question before the files ever reach Spiral. "Ask What to Do With
Dropped Files" in Preferences turns the question off, and then dragging inside Spiral
moves, Ctrl makes it a copy, Ctrl+Shift makes a link, and drags from other applications
copy.
A drag starts anywhere on a row or a grid tile, and a folder accepts a drop anywhere on
its row. Several items dragged from the grid gather from where they stand into a pile under
the pointer, with how many there are on it. Drop targets are folders in the view, breadcrumbs and sidebar entries except
Favorites; Trash takes a drop as well, and trashes what lands on it. A drag held for a
moment over a folder, a breadcrumb or a sidebar entry opens it, so files can be carried
into a folder that is nowhere on screen when the drag starts. Cut, copy and paste use the usual clipboard format for files, so they work
with other file managers; files waiting on the clipboard as a cut are shown faded until they
are pasted. An image on the clipboard with no files behind it — a screenshot, say —
pastes into the folder as "Pasted Image.png". What a paste leaves in the folder is selected
once it lands, ready for whatever is done to it next. "Paste Into Folder" pastes into a
selected folder without entering it.

"New Folder…" and "New Document" both ask for a name before they make anything, and what
they make is selected once it is there, ready to be opened or renamed. What "New Document"
offers is what is in the XDG templates folder, `~/Templates` as a rule: a document per
file, a submenu per folder, and "Empty Document" at the end, which is all it offers where
there are no templates. The name starts as the template's own, with everything but the
extension selected, so typing replaces the name and Return alone takes it as it is; a
document started from a template is a copy of it.

"Copy to…" and "Move to…", which the Menus page of Preferences turns on, ask for a folder
instead of using the clipboard, in a picker attached to the window: the sidebar, the folders of the location and nothing else, with
New Folder in the header for a destination that does not exist yet. Ctrl+L or a click on
the current folder types a location, Ctrl+R reads it again, and the button takes the
folder selected, or the one on screen when nothing is. In a window too narrow for both
panes the sidebar folds away, and the button at the left of the header brings it back
over the folders. "Extract To…" asks the same way.
"Paste as Link" and, when turned on in Preferences, "Create Link" make symbolic links; a
link beside its target is called "Link to name". "New Folder with Selection…", with two or
more items selected, asks for a name, starting from what the names have in common, and
moves them into a new folder of that name; one undo moves them back and removes the folder.

F2 renames. With one file selected it is a popover over the file, with the name selected
up to its extension; with several, it is a dialog that renames them all by one rule —
a shared name with numbers after it, or some text of the old names replaced by other text.
The names it would give are listed as the rule is typed, and it refuses to rename while
two of them would collide or take a name the folder already has. One undo puts them all
back. A new name, here or for a new folder or document, is refused while it holds a "/",
is "." or "..", is taken, or is longer than the filesystem of a local folder allows (255
bytes on most); one starting with a dot is allowed with a word that the item will be
hidden.

Delete moves to trash, Shift+Delete deletes for good after asking; the menu entry for it
is off by default and lives in Preferences under Optional Context Menu Actions, with
"Open in New Tab", "Open in New Window" and "Create Link"; their shortcuts (Ctrl+Return,
Shift+Return, Ctrl+M) work whether the menu shows them or not. Locations
that cannot trash (some shares) offer permanent deletion instead. Inside Trash the menu
offers "Restore From Trash" and "Delete From Trash". Everything else about operations,
conflicts and undo is in [file-operations.md](file-operations.md).

Executable files get "Run as a Program": scripts run in the terminal so their output can
be read, binaries start on their own, and a desktop entry starts the application it names.
Opening an AppImage, a program or a desktop entry of type Application on this machine starts
it, unless a default application has been chosen for AppImages; scripts
and PE executables open in what opens their type. One that is not marked executable, as
nothing downloaded or sent is, asks first, with the command a desktop entry runs, and
"Mark as Executable and Run" marks it for every class that can read it. Nothing on a share
or a server starts this way. In Favorites, "Open Item Location" jumps to the
folder holding the item and selects it there.

When "AppImage Management" is turned on in Preferences under Behavior, opening a local
Type 2 AppImage outside `~/Applications` offers "Install and Run" (moves it into
`~/Applications`, marks it executable, writes a sanitized desktop launcher and extracted
icon without executing the bundle, and launches it) or "Run Once". Installed AppImages in
`~/Applications` start directly on click and offer "Settings…" and "Uninstall…" in their
context menu. "Settings…" configures an HTTPS update source (GitHub, GitLab, or Codeberg
Releases, or a direct `.AppImage` URL, pre-filled from embedded `.upd_info` metadata when
present), an optional asset filename filter, per-app auto-update opt-in, manual update
checks, and custom launch arguments and environment variables serialized into the managed
launcher. Applying an update verifies Type 2 magic, host CPU architecture, and published
SHA-256 checksums before moving the previous version to Trash and swapping the updated
bundle into place. "Uninstall…" moves the bundle to Trash and removes its managed desktop
launcher, icon, and saved settings. Clearing or setting the executable bit on an AppImage
in `~/Applications` removes or recreates its launcher entry automatically.

## Touch

On a touchscreen a tap follows the click policy in Preferences (double-tap to open by
default, or single-tap when Single Click is chosen), and a finger dragged over the files
scrolls them. In a file dialog a single tap selects a file and a double-tap opens a folder
or accepts a file, while saving over a file uses the dialog's Save button. Holding a finger on something stands
in for the right click: the file, sidebar entry, breadcrumb or desktop icon held is
selected and its menu opens while the finger is still down. Lifting the finger leaves the
menu open; moving it on instead closes the menu and picks the files up to drag them, or a
bookmark or tag to move it up or down the sidebar, which a finger dragged straight away
never does.

The menu of a file opened that way has "Select", which starts selection mode with that file
selected. A tap then adds a file to the selection or takes it out again, and a bar under
the view says what is selected, with Cut, Copy, Move to Trash and the rest of the menu
behind the last button. Selection mode stays active even with zero items selected until you
dismiss it with Cancel, Escape, Ctrl+Shift+S, or the window menu.

When the window is narrow enough for the sidebar to fold away, a finger swiped in from
the edge brings it out and a swipe back puts it away; a touchpad is left out of this, so
scrolling sideways never pulls the sidebar out.

## Preview

Space shows the selected file without opening an application, and closes the preview
again; Escape closes it too. It takes one file: with several selected, Space does
nothing. Pictures and text files are drawn by Spiral itself, and PDFs a page at a time.
Text and source files are shown in a read-only monospace view with syntax highlighting
matching the active light or dark appearance and line numbers down the side. Lines are not
wrapped, since source is read the way it was written, and long ones scroll sideways. The
Left and Right arrows walk through the folder without leaving the
preview, Page Up and Page Down turn the pages of a PDF, and Return hands the file to its
application. The preview has no close button: it is a preview, and the keys that opened it
close it again. Video and sound are not played; they show their thumbnail, or their icon
with their type and size, as anything else Spiral cannot draw does.

The preview takes the proportions of what it holds, and takes them before it opens, so it
does not resize itself in front of you. A picture opens at its own size, read from the
file header and turned the way its EXIF tag says, within the window it opens over; one
with fewer pixels than 560 by 420 is enlarged to that many in its own proportions, so the
preview is not the size of a stamp and has no empty space around it. A PDF page fills as
much of the window as its proportions allow, and text gets a page to read on. Walking to
the next file shows its thumbnail, where there is one already, until the file itself has
loaded. Ctrl with + and -, Ctrl and the wheel, or the buttons in the bar under the picture
zoom a picture or a page around its middle; Ctrl+0 fits it back into the window, zooming
out stops there rather than counting below it, and a zoomed picture is moved by dragging
it. Two fingers pinch a picture smaller or spread it larger, and a double tap of a finger
takes it from the fit to its full size, or twice the fit for a small one, and back.

PDF pages are drawn by `pdftoppm` from poppler-utils, or `mutool` where it is missing, in
the same bubblewrap sandbox as the thumbnailers, and like them not at all where bubblewrap
is missing; a page is drawn the first time it is turned to. Pictures and drawn pages are
decoded by the compositor's picture loader, in a process of its own. Text files are shown
up to 256 kB, and images up to 128 MB and 80 megapixels; a larger image shows its thumbnail.
A file is only loaded once it has been selected for a moment, so holding an arrow down runs
through a folder without loading every file on the way.

## Favorites

"Add to Favorites" stars files and folders. They show up under Favorites in the sidebar,
which is the `starred:///` location; it lists every starred item including hidden ones
and quietly drops entries that no longer exist. An item trashed or deleted here loses its
star at once, along with everything starred inside a folder, and does not get it back
when restored. Removing items from Favorites while looking at it takes them off the list
at once, and the toast that says so has an Undo button. The list is a plain file, `~/.local/share/spiral/starred`, one URI per
line.

## Tags

Off by default; "Color Tags" in Preferences turns them on. Seven tags named after their
colors come with it. There are never more than seven: remove one, and "New Tag…" in the
menu of a tag in the sidebar makes another, with a name and one of the seven colors or a
color of your own from the color dialog. A file carries one tag at a time, and is washed
with its color: across its row in the list and column views, behind its name in the grid.

The context menu of a selection shows the tags as a row of dots: a click puts the tag on
every selected file in place of the one it had, or takes it off when they all have it; a
dot with a tick is on all of them, a faded tick on some. Dropping files on a tag in the
sidebar gives them that tag, in place of their own.

Each tag in the sidebar opens the list of what carries it; the "Tags" crumb above it lists
every tagged file. A tag's own menu there renames it, changes its color, removes it, or
makes a new one. Renaming and removing rewrite every file known to carry the tag, so
removing asks first. Removing every tag brings the seven colors back. Dragging a tag up or
down the sidebar reorders the tags, there and in the context menu.

A file's tags are the `user.xdg.tags` extended attribute on the file itself, the one other
programs use too, so they survive a rename, a move or a copy, and other programs see them and
Spiral sees theirs. That also means they live only where the filesystem keeps extended
attributes: files on a network share or a FAT-formatted stick cannot be tagged. Since no
program can ask every file on the disk, Spiral keeps an index of which files carry which
tag, `~/.local/share/spiral/tags`, one `tag<TAB>uri` line per pair; a file tagged elsewhere
or moved by another program joins it when a listing shows it, provided the tag is one on
offer, and an entry that has stopped being true is dropped when the tag is listed. A
folder seen under two paths, through a link or a bind mount as well as where it is, is in
the index under both and listed once, and so is a favorite starred under both. A file
trashed or deleted here leaves the index, and its tag's list, at once. Every Spiral running,
the file chooser as well, follows the index, so a file tagged in one window shows up at once
in a tag's list open in another, and what is selected there stays selected. Restored from the
trash it comes back, and so do the tagged files inside a folder trashed since Spiral
started; those in one trashed earlier come back when a listing shows them. The tags
themselves, name and color each, are the `tags` setting.

## Properties

Alt+Return or Ctrl+I. Type, size (folders are summed in the background), location, times
(modified, accessed, and created where the filesystem keeps it), default application. The
button beside the location opens the folder the item is in, with the item selected; a
link also shows its target, with a button to the target's folder, and an item in the trash
shows the folder it was trashed from, with a button there, and when it was trashed. A
folder has a Disk page: how full the disk is; the volume, with its format, label, where
it is mounted, the device, a btrfs subvolume and compression, and encryption; and the
drive, with its model, its kind (NVMe, SSD, HDD, USB drive, SD card),
its size, the partition table (GPT or MBR) and the partition. The volume and the drive
come from UDisks, and without it the page has what the mount says. On a disk device the page
offers "Open in Disks" when the Disks utility is installed. A single folder can be given a custom icon; the picture's path is kept in the
folder's `user.spiral.icon` extended attribute, so it goes with the folder when it is moved
or copied. The picture is decoded like any other, and the folder's usual icon shows until it is. For a single local file there
is a Permissions page with owner, group and others as dropdowns and an Executable switch;
it is read-only unless you own the file. A folder you own also gets "Change Permissions
for Enclosed Files…", which sets owner, group and others apart for the files and the
folders inside it, the folder included, leaving what is left at Unchanged alone; it runs
as an operation, leaves links alone, and says how many items it could not change.

## Details

F8, or "Show Details" in the view menu, opens a panel on the right of the window about
what is selected in the pane in charge, and follows the selection as it moves. One file:
its thumbnail, name and type, the MIME type, the size (a folder's number of items, where
item counts are on), the folder it is in when that is not the one on screen, a link's
target, where an item in the trash came from and when it was trashed, the times, the
owner, the group and the permissions. Several: how many, their type when they share one,
and the size of the files among them; folders are left for Properties to add up. A photo,
a recording or a video on this machine also says what it carries itself, above the rest: a
picture its size, and from its EXIF when it was taken (on the camera's clock, as a date
whatever the date preference), the camera, the lens and the exposure, raw files from the
camera included; a recording its title, artist, album, track, year and genre, its length
and its sound, with the bit depth of lossless sound and the average bitrate where the
stream does not give one; a video its size, upright when the phone was held upright, its
length, its video and sound streams, how many sound tracks it has and the languages of its
subtitles; a PDF its pages, page size, title and author, from `pdfinfo` in poppler-utils;
an OpenDocument or Office Open XML file its title, author, pages and words, or slides; an
EPUB its title and author. That is read by the bundled `spiral-thumbnailer` in the
thumbnailers' sandbox, `ffprobe` for recordings and videos and `pdfinfo` for PDFs, and
never by Spiral itself, so without bubblewrap there is none of it. Where a photo was taken
is not read at all. Nothing selected: the folder itself, with its number of items and the
free space on its disk. The Properties button at the bottom opens Properties for the same
files, which is where anything is changed. The panel reads a file once the selection has
stayed on it for a moment, so holding an arrow down does not read every file on the way.
It stays open as you leave it, for new windows too, and a window narrower than roughly 900
px leaves it closed until it grows.

## Command line

    spiral                    # a new window at the home folder
    spiral ~/Music /tmp       # a new window with a tab per path
    spiral -w ~/Music /tmp    # a window per path
    spiral -s ~/notes.txt     # the parent folder, with the file selected
    spiral trash:///          # URIs work too
    spiral -q                 # close every window and quit
    spiral --version

Every call opens new windows in the running instance. `-q` stops
running file operations first, cleaning up partial files the same way the stop button
does.
