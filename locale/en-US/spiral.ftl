# The English of Spiral's strings.

grid-view = Grid View
list-view = List View
column-view = Column View
name = Name
size = Size
type = Type
modified = Modified
trashed = Trashed
custom = Custom
red = Red
orange = Orange
yellow = Yellow
green = Green
blue = Blue
purple = Purple
grey = Gray
none = None
folder-names-cannot-contain = Folder names cannot contain “/”.
file-names-cannot-contain = File names cannot contain “/”.
a-folder-cannot-be-called-name = A folder cannot be called “{ $name }”.
a-file-cannot-be-called-name = A file cannot be called “{ $name }”.
folder-name-is-too-long = Folder name is too long.
file-name-is-too-long = File name is too long.
folders-with-at-the-beginning-of = Folders with “.” at the beginning of their name are hidden.
files-with-at-the-beginning-of = Files with “.” at the beginning of their name are hidden.
# goes into duplicate names, as in “report (copy).pdf”.
copy = copy
computer = Computer
system = System
size-volume = { $size } Volume
volume = Volume
device-is-not-mounted = Device is not mounted.
home = Home
file-system = File System
trash = Trash
recent = Recent
favorites = Favorites
folder = Folder
broken-link = Broken Link
accessed = Accessed
created = Created
owner = Owner
group = Group
permissions = Permissions
date-modified = Date Modified
mime-type = MIME Type
image = Image
video = Video
audio = Audio
plain-text = Plain Text
markdown-document = Markdown Document
html-document = HTML Document
rust-source = Rust Source
python-script = Python Script
pdf-document = PDF Document
zip-archive = ZIP Archive
tar-archive = Tar Archive
gzip-tar-archive = Gzip Tar Archive
xz-tar-archive = XZ Tar Archive
zstandard-tar-archive = Zstandard Tar Archive
n-7-zip-archive = 7-Zip Archive
appimage = AppImage
program = Program
desktop-entry = Desktop Entry
json-document = JSON Document
toml-document = TOML Document
binary-file = Binary File
count-item =
    { $count ->
        [one] { $count } item
       *[other] { $count } items
    }
yesterday = Yesterday
no-application-is-installed-to-open = No application is installed to open this file.
renaming-count-file =
    { $count ->
        [one] Renaming { $count } file
       *[other] Renaming { $count } files
    }
creating-folder-name = Creating folder “{ $name }”
creating-name = Creating “{ $name }”
saving-pasted-image = Saving pasted image
compressing-to-name = Compressing to “{ $name }”
changing-permissions-in-folder = Changing permissions in “{ $folder }”
renamed-to-name = Renamed to “{ $name }”
renamed-count-file =
    { $count ->
        [one] Renamed { $count } file
       *[other] Renamed { $count } files
    }
created-folder-name = Created folder “{ $name }”
created-name = Created “{ $name }”
changed-permissions-in-folder = Changed permissions in “{ $folder }”
moved-count-file =
    { $count ->
        [one] Moved { $count } file
       *[other] Moved { $count } files
    }
saved-pasted-image = Saved pasted image
opens-on-any-system-without-extra = Opens on any system without extra software
small-archives-slower-to-create = Small archives, slower to create
fast-to-create-and-to-extract = Fast to create and to extract
small-archives-may-need-an-extra = Small archives, may need an extra program to open
widely-supported-larger-archives = Widely supported, larger archives
bubblewrap-is-not-installed-so-archive = bubblewrap is not installed, so archive tools cannot be run safely
extracting-name = Extracting “{ $name }”
creating-zip-archives-needs-zip-or = Creating zip archives needs zip or 7-Zip
n-7-zip-is-required-to-create-7z = 7-Zip is required to create 7z archives
tar-is-required-to-create-tar = tar is required to create tar archives
compressing = Compressing…
cancelled = Canceled
paused = Paused
failed = Failed
done-of-total = { $done } of { $total }
done-of-total-file =
    { $total ->
        [one] { $done } of { $total } file
       *[other] { $done } of { $total } files
    }
preparing-count-file =
    { $count ->
        [one] Preparing… { $count } file
       *[other] Preparing… { $count } files
    }
waiting-for-your-answer = Waiting for your answer
the-permissions-of-count-item-could =
    { $count ->
        [one] The permissions of { $count } item could not be changed.
       *[other] The permissions of { $count } items could not be changed.
    }
only-files-folders-and-links-can = Only files, folders and links can be copied
# name of a symbolic link, as in “Link to report.pdf”.
link-to-name = Link to { $name }
# file name given to an image pasted from the clipboard.
pasted-image = Pasted Image
enter-a-valid-file-name = Enter a valid file name.
location-does-not-exist = Location does not exist.
choose = Choose
open = Open
save = Save
search-folder = Search folder…
enter-location = Enter location…
edit-location = Edit Location
back = Back
forward = Forward
parent-folder = Parent Folder
search = Search
sort = Sort
show-hidden-files = Show Hidden Files
larger-icons = Larger Icons
smaller-icons = Smaller Icons
a-z = A–Z
z-a = Z–A
last-modified = Last Modified
first-modified = First Modified
places = Places
bookmarks = Bookmarks
folder-is-empty = Folder is Empty
file-name = File name
filter = Filter
cancel = Cancel
clear = Clear
pause = Pause
resume = Resume
new-folder = New Folder
a-folder-with-this-name-already = A folder with this name already exists.
folder-name = Folder name
create = Create
title = Title
author = Author
pages = Pages
page-size = Page Size
words = Words
slides = Slides
artist = Artist
album = Album
album-artist = Album Artist
track = Track
year = Year
genre = Genre
dimensions = Dimensions
duration = Duration
taken = Taken
camera = Camera
lens = Lens
exposure = Exposure
audio-tracks = Audio Tracks
subtitles = Subtitles
value-mm = { $value } mm
value-s = { $value } s
value-fps = { $value } fps
mono = Mono
stereo = Stereo
count-channel =
    { $count ->
        [one] { $count } channel
       *[other] { $count } channels
    }
value-khz = { $value } kHz
value-kbit-s = { $value } kbit/s
value-bit = { $value }-bit
restore = Restore
empty-trash = Empty Trash
items-in-trash-can-be-restored = Items in Trash can be restored or permanently removed.
could-not-open-folder = Could Not Open Folder
no-results-found = No Results Found
try-a-different-search-term-or = Try a different search term or adjust the filters.
trash-is-empty = Trash is Empty
no-favorites = No Favorites
star-files-and-folders-to-find = Star files and folders to find them here.
no-recent-files = No Recent Files
no-tagged-files = No Tagged Files
anything = Anything
folders = Folders
documents = Documents
images = Images
videos = Videos
pdf = PDF
spreadsheets = Spreadsheets
any-time = Any Time
today = Today
past-week = Past Week
past-month = Past Month
past-year = Past Year
both = Both
content = Content
location = Location
original-location = Original Location
trashed-on = Trashed On
collapse = Collapse
expand = Expand
favorite = Favorite
this-computer = This Computer
removable-drives = Removable Drives
network = Network
hide-hidden-drives = Hide Hidden Drives
show-count-hidden-drive =
    { $count ->
        [one] Show { $count } Hidden Drive
       *[other] Show { $count } Hidden Drives
    }
no-drives-found = No Drives Found
free-free-of-total = { $free } free of { $total }
free-room = { $free } free
locked-click-to-unlock = Locked: click to unlock
not-mounted-click-to-mount = Not mounted: click to mount
eject = Eject
desktop = Desktop
root = Root
devices = Devices
tags = Tags
nothing-was-trashed-or-deleted = Nothing was trashed or deleted
retry = Retry
skip = Skip
this-location-does-not-support-trashing = This location does not support trashing. Delete it permanently instead, along with any other item that cannot be trashed either?
this-location-does-not-support-trashing-delete = This location does not support trashing. Delete it permanently instead?
cannot-move-name-to-trash = Cannot Move “{ $name }” to Trash
delete-permanently = Delete Permanently
you-cannot-move-a-folder-into = You cannot move a folder into itself.
you-cannot-copy-a-folder-into = You cannot copy a folder into itself.
the-destination-folder-is-inside-the = The destination folder is inside the source folder.
ok = OK
enter-password = Enter Password
name-is-password-protected = “{ $name }” is password protected
program-takes-the-password-on-its = { $program } is given the password on its command line, where other programs can read it while it runs. With 7-Zip installed, the password is passed privately.
extract = Extract
merging-will-ask-for-confirmation-before = Merging will ask for confirmation before replacing any files in the folder that conflict with the files being copied.
another-file-with-the-same-name = Another file with the same name already exists in “{ $folder }”. Replacing it will overwrite its content.
original-folder = Original folder
merge-with = Merge with
original-file = Original file
replace-with = Replace with
select-a-new-name-for-the = Select a New Name for the Destination
reset = Reset
apply-this-action-to-all-files = Apply this action to all files and folders
rename = Rename
merge = Merge
replace = Replace
size-size = Size: { $size }
last-modified-date = Last modified: { $date }
show-file-operations = Show File Operations
undo = Undo
show = Show
a-file-with-this-name-already = A file with this name already exists.
new-file = New File
an-item-with-this-name-already = An item with this name already exists.
find-replace = Find & Replace
add-text = Add Text
numbering = Numbering
find = Find
text = Text
append-before-extension = Append Before Extension
prefix = Prefix
start-at = Start At
digits = Digits
preview = Preview
batch-rename = Batch Rename
archive = Archive
archive-name = Archive Name
format = Format
compress = Compress
copy-to-folder = Copy to Folder
copy-here = Copy Here
move-to-folder = Move to Folder
move-here = Move Here
link-here = Link Here
extract-to-folder = Extract to Folder
extract-here = Extract Here
up = Up
name-will-be-permanently-deleted-and = “{ $name }” will be permanently deleted and cannot be recovered.
count-item-will-be-permanently-deleted =
    { $count ->
        [one] { $count } item will be permanently deleted and cannot be recovered.
       *[other] { $count } items will be permanently deleted and cannot be recovered.
    }
delete-permanently-2 = Delete Permanently?
delete = Delete
empty-trash-2 = Empty Trash?
all-items-in-the-trash-will = All items in the Trash will be permanently deleted.
run-program = Run Program?
name-is-not-marked-as-executable = “{ $name }” is not marked as executable. Make it executable and run it?
it-runs-command = It runs: { $command }
run = Run
default = Default
no-applications-found = No applications found
filter-applications = Filter applications…
show-all-applications = Show All Applications
always-use-for-this-file-type = Always Use for This File Type
open-with = Open With
enter-the-passphrase-to-unlock-name = Enter the passphrase to unlock “{ $name }”.
passphrase = Passphrase
unlock-drive = Unlock Drive
unlock = Unlock
lock = Lock
star = Star
visible-columns = Visible Columns
first = First
second = Second
third = Third
captions-are-shown-under-file-names = Captions are shown under file names in the grid view.
captions = Captions
pattern = Pattern
select-items-matching = Select Items Matching
select = Select
local-files-only = Local Files Only
always = Always
never = Never
display = Display
sort-folders-before-files = Sort Folders Before Files
expandable-folders-in-list-view = Expandable Folders in List View
remember-view-per-folder = Remember View Per Folder
open-media-folders-in-grid-view = Open Media Folders in Grid View
formatting = Formatting
file-sizes = File Sizes
decimal-1000 = Decimal (1000)
binary-1024 = Binary (1024)
dates = Dates
relative = Relative
full = Full
sidebar = Sidebar
show-file-system = Show File System
show-favorites = Show Favorites
show-computer-page = Show Computer Page
computer-system-summary = Computer System Summary
start-new-windows-at = Start New Windows At
colour-tags = Color Tags
interaction = Interaction
open-items-with = Open Items With
double-click = Double Click
single-click = Single Click
ask-on-drag-and-drop = Ask on Drag and Drop
performance = Performance
thumbnails = Thumbnails
maximum-thumbnail-size-mb = Maximum Thumbnail Size (MB)
count-items-in-folders = Count Items in Folders
search-in-subfolders = Search in Subfolders
context-menu = Context Menu
create-link = Create Link
open-in-new-tab = Open in New Tab
open-in-new-window = Open in New Window
copy-to = Copy to…
move-to = Move to…
application-actions = Application Actions
application-actions-description = Actions added to the file context menu by other applications.
layout = Layout
arrangement = Arrangement
align-to-grid = Align to Grid
free = Free
sorted = Sorted
alignment = Alignment
right = Right
left = Left
icon-size = Icon Size
icon-spacing = Icon Spacing
show-captions = Show Captions
items = Items
home-folder = Home Folder
mounted-drives = Mounted Drives
show-on-every-display = Show on Every Display
preferences = Preferences
views = Views
behaviour = Behavior
general = General
calculating = Calculating…
list-files-only = List Files Only
access-files = Access Files
create-and-delete-files = Create and Delete Files
read-only = Read-Only
read-and-write = Read and Write
others = Others
executable = Executable
allow-running-as-a-program = Allow running as a program
you-are-not-the-owner-so = You are not the owner, so you cannot change these permissions.
change-permissions-for-enclosed-files = Change Permissions for Enclosed Files…
properties = Properties
unchanged = Unchanged
change-permissions-for-enclosed-files-2 = Change Permissions for Enclosed Files
change = Change
for-name-and-everything-in-it = For “{ $name }” and everything in it.
files = Files
previous-page = Previous Page
next-page = Next Page
zoom-out = Zoom Out
zoom-in = Zoom In
fit = Fit
fit-to-window = Fit to Window
open-in-terminal = Open in Terminal
open-item-location = Open Item Location
open-item-location-in-new-tab = Open Item Location in New Tab
open-with-2 = Open With…
run-as-a-program = Run as a Program
cut = Cut
copy-2 = Copy
copy-to-other-pane = Copy to Other Pane
move-to-other-pane = Move to Other Pane
paste-into-folder = Paste Into Folder
extract-to = Extract to…
new-folder-with-selection = New Folder with Selection…
compress-2 = Compress…
add-to-favorites = Add to Favorites
remove-from-favorites = Remove from Favorites
restore-from-trash = Restore from Trash
rename-2 = Rename…
move-to-trash = Move to Trash
delete-permanently-3 = Delete Permanently…
delete-from-trash = Delete from Trash…
unmount = Unmount
new-folder-2 = New Folder…
new-document = New Document…
new-document-2 = New Document
paste = Paste
paste-as-link = Paste as Link
select-all = Select All
add-to-bookmarks = Add to Bookmarks
empty-document = Empty Document
remove-bookmark = Remove Bookmark
show-in-sidebar = Show in Sidebar
hide-from-sidebar = Hide from Sidebar
show-hidden-places = Show Hidden Places
copy-location = Copy Location
move-tab-left = Move Tab Left
move-tab-right = Move Tab Right
move-tab-to-new-window = Move Tab to New Window
close-other-tabs = Close Other Tabs
close-tab = Close Tab
show-all-tabs = Show All Tabs
all-tabs = All Tabs
close-window = Close Window
next-tab = Next Tab
previous-tab = Previous Tab
invert-selection = Invert Selection
mount = Mount
show-on-computer-page = Show on Computer Page
hide-from-computer-page = Hide from Computer Page
count-selected =
    { $count ->
        [one] { $count } Selected
       *[other] { $count } Selected
    }
selection-mode = Selection Mode
done = Done
search-files = Search files…
card-view = Card View
operations-percent = Operations ({ $percent }%)
view = View
file = File
edit = Edit
go = Go
window = Window
details = Details
split-view = Split View
switch-pane = Switch Pane
grid = Grid
list = List
columns = Columns
normal-size = Normal Size
visible-columns-2 = Visible Columns…
captions-2 = Captions…
new-tab = New Tab
navigation = Navigation
reload = Reload
windows-tabs = Windows & Tabs
new-window = New Window
reopen-closed-tab = Reopen Closed Tab
quick-preview = Quick Preview
redo = Redo
could-not-change-the-permissions = Could not change the permissions
drive-ejected = Drive ejected
drive-locked = “{ $name }” locked
untitled-document = Untitled Document
count-item-selected =
    { $count ->
        [one] { $count } item selected
       *[other] { $count } items selected
    }
link-target = Link Target
moving-name-to-folder = Moving “{ $name }” to “{ $folder }”
moving-count-file-to-folder =
    { $count ->
        [one] Moving { $count } file to “{ $folder }”
       *[other] Moving { $count } files to “{ $folder }”
    }
copying-name-to-folder = Copying “{ $name }” to “{ $folder }”
copying-count-file-to-folder =
    { $count ->
        [one] Copying { $count } file to “{ $folder }”
       *[other] Copying { $count } files to “{ $folder }”
    }
moving-name-to-trash = Moving “{ $name }” to trash
moving-count-file-to-trash =
    { $count ->
        [one] Moving { $count } file to trash
       *[other] Moving { $count } files to trash
    }
deleting-name = Deleting “{ $name }”
deleting-count-file =
    { $count ->
        [one] Deleting { $count } file
       *[other] Deleting { $count } files
    }
restoring-name = Restoring “{ $name }”
restoring-count-file =
    { $count ->
        [one] Restoring { $count } file
       *[other] Restoring { $count } files
    }
extracting-count-archive =
    { $count ->
        [one] Extracting { $count } archive
       *[other] Extracting { $count } archives
    }
creating-link-to-name = Creating link to “{ $name }”
creating-count-link =
    { $count ->
        [one] Creating { $count } link
       *[other] Creating { $count } links
    }
moved-name = Moved “{ $name }”
copied-name = Copied “{ $name }”
copied-count-file =
    { $count ->
        [one] Copied { $count } file
       *[other] Copied { $count } files
    }
moved-name-to-trash = Moved “{ $name }” to trash
moved-count-file-to-trash =
    { $count ->
        [one] Moved { $count } file to trash
       *[other] Moved { $count } files to trash
    }
deleted-name = Deleted “{ $name }”
deleted-count-file =
    { $count ->
        [one] Deleted { $count } file
       *[other] Deleted { $count } files
    }
restored-name = Restored “{ $name }”
restored-count-file =
    { $count ->
        [one] Restored { $count } file
       *[other] Restored { $count } files
    }
extracted-name = Extracted “{ $name }”
extracted-count-archive =
    { $count ->
        [one] Extracted { $count } archive
       *[other] Extracted { $count } archives
    }
created-link-to-name = Created link to “{ $name }”
created-count-link =
    { $count ->
        [one] Created { $count } link
       *[other] Created { $count } links
    }
renaming-name-to-new-name = Renaming “{ $name }” to “{ $new_name }”
count-second =
    { $count ->
        [one] { $count } second
       *[other] { $count } seconds
    }
count-minute =
    { $count ->
        [one] { $count } minute
       *[other] { $count } minutes
    }
count-hour =
    { $count ->
        [one] { $count } hour
       *[other] { $count } hours
    }
cannot-extract-name-install-programs = Cannot extract “{ $name }”: install { $programs }
done-time-left-rate-s = { $done }, { $time } left ({ $rate }/s)
number-of-total = { $number } of { $total }
error-while-trashing-name = Error While Trashing “{ $name }”
error-while-moving-name = Error While Moving “{ $name }”
error-while-copying-name = Error While Copying “{ $name }”
error-while-deleting-name = Error While Deleting “{ $name }”
error-while-renaming-name = Error While Renaming “{ $name }”
merge-folder-name = Merge Folder “{ $name }”?
replace-file-name = Replace File “{ $name }”?
a-file-named-name-exists-in-folder = A file with this name is already in “{ $folder }”. Replacing it writes over what it holds.
replace-count-files =
    { $count ->
        [one] Replace { $count } File?
       *[other] Replace { $count } Files?
    }
files-with-these-names-exist-in-folder = Files with these names are already in “{ $folder }”. Replacing them writes over what they hold.
cut-count-item =
    { $count ->
        [one] Cut { $count } item
       *[other] Cut { $count } items
    }
copied-count-item =
    { $count ->
        [one] Copied { $count } item
       *[other] Copied { $count } items
    }
new-tag = New Tag
new-tag-2 = New Tag…
add = Add
custom-2 = Custom…
tag-colour = Tag Color
remove = Remove
remove-2 = Remove…
remove-tag-name = Remove Tag “{ $name }”?
no-file-carries-it = No file carries it.
it-will-be-taken-off-the =
    { $count ->
        [one] It will be taken off the { $count } file that carries it.
       *[other] It will be taken off the { $count } files that carry it.
    }
could-not-tag-name = Could not tag “{ $name }”
change-icon = Change Icon…
reset-icon = Reset Icon
select-custom-icon = Select Custom Icon
could-not-change-icon = Could Not Change Icon
could-not-paste-image = Could Not Paste Image
disk = Disk
usage = Usage
used = Used
capacity = Capacity
label = Label
mounted-at = Mounted At
device = Device
subvolume = Subvolume
compression = Compression
access = Access
encryption = Encryption
drive = Drive
model = Model
partition-table = Partition Table
partition = Partition
open-in-disks = Open in Disks
nvme = NVMe
optical-drive = Optical drive
sd-card = SD card
usb-flash-drive = USB flash drive
usb-drive = USB drive
hdd = HDD
ssd = SSD
arrange-icons = Arrange Icons
in-a-grid = In a Grid
by-sort-order = By Sort Order
anywhere = Anywhere
sort-by = Sort By
reversed-order = Reversed Order
sort-now = Sort Now
desktop-settings = Desktop Settings…
terminal = Terminal
automatic = Automatic
sort-order = Sort Order
main-display = Main Display
open-parent-folder = Open Parent Folder
open-original-folder = Open Original Folder
open-link-target-location = Open Link Target Location
mixed = Mixed
unsupported-server-scheme = “{ $scheme }://” addresses are not supported.
server-address-cannot-include-password = Server addresses cannot include a password.
server-address-needs-host = Enter a server name or IP address.
invalid-server-address = Invalid server address: { $detail }
user-on-host = { $user } on { $host }
vfs-service-unavailable = Remote mount service is unavailable.
supported-server-addresses = Supported addresses: { $schemes }
dav-cleartext-notice = Plain WebDAV sends passwords and files without encryption. Prefer davs:// when available.
forget-this-server = Forget This Server
recent-servers = Recent Servers
server-address = Server Address
connecting = Connecting…
connect = Connect
connect-to-server = Connect to Server
connect-to-server-ellipsis = Connect to Server…
authentication-required = Authentication Required
unknown-host-key-title = Unknown Host Key
unknown-host-key-body = The authenticity of host “{ $host }” (port { $port }) cannot be verified. Check its fingerprint before connecting.
changed-host-key-title = Host Key Has Changed
changed-host-key-body = The host key for “{ $host }” (port { $port }) does not match the saved key. Someone may be intercepting the connection, or the server key may have been replaced.
key-algorithm = Algorithm
sha256-fingerprint = SHA-256 Fingerprint
remember-host-key = Remember Host Key
connect-anyway = Connect Anyway
untrusted-certificate-title = Untrusted Certificate
untrusted-certificate-body = The certificate for “{ $host }” (port { $port }) could not be trusted: { $reason }
certificate-subject = Subject
certificate-issuer = Issuer
remember-certificate = Remember Certificate
unlock-device-title = Unlock “{ $name }”
unlock-device-default-body = Unlock the device and switch its USB connection to file transfer, then try again.
try-again = Try Again
connect-to-uri = Enter credentials for { $uri }.
connect-anonymously = Connect Anonymously
username = Username
domain = Domain
password = Password
remember-password = Password Storage
forget-immediately = Forget Immediately
remember-until-logout = Remember Until Logout
remember-forever = Remember Forever
disconnect = Disconnect
force-disconnect = Force Disconnect
forget-server = Forget Server
not-connected = Not Connected
no-servers-found = No Servers Found
no-servers-found-description = Machines that announce themselves on the network appear here. Others are reached with “Connect to Server…”.
no-shared-folders = No Shared Folders
connection-lost-reason = Connection lost: { $reason }
cannot-run-remote-program = Programs on remote locations cannot be run.
about-summary = Browse and manage your files
file-operations = File Operations
file-operations-running =
    { $count ->
        [one] { $count } file operation running
       *[other] { $count } file operations running
    }
file-operation-failed = File Operation Failed
all-file-operations-done = All file operations are done
show-details = Show Details
drive-unmounted = Drive unmounted
drive-unmounted-siblings-remain = Unmounted; other partitions on this drive are still mounted
drive-is-in-use = “{ $name }” is in use
drive-busy-apps = Applications still have files open on this drive:
drive-busy-generic = Close files or applications using this drive and try again.
force-eject = Eject Anyway
force-lock = Lock Anyway
unit-bytes = B
unit-kb = kB
unit-mb = MB
unit-gb = GB
unit-tb = TB
unit-pb = PB
unit-kib = KiB
unit-mib = MiB
unit-gib = GiB
unit-tib = TiB
unit-pib = PiB
preview-truncated = Showing the first { $limit } of this file.
syncing-to-drive = Syncing to drive…
drive-op-ejecting = Syncing and ejecting…
drive-op-locking = Syncing and locking…
drive-op-waiting-transfers = Waiting for transfers to finish…
drive-writing-data = Writing data to “{ $name }”. Do not unplug the drive.
drive-safe-to-remove = “{ $name }” is safe to remove
drive-transfers-heading = “{ $name }” has active transfers
drive-transfers-body = Wait for these transfers to finish before removing this drive:
drive-transfers-paused-warning = Some transfers are paused. Resume or cancel them so the drive can finish.
keep-copying = Keep Copying
cancel-transfers-and-eject = Cancel Transfers & Eject
cancel-transfers-and-lock = Cancel Transfers & Lock
eject-when-finished = Eject When Finished
lock-when-finished = Lock When Finished
drive-eject-queued = Will eject “{ $name }” when transfers finish
drive-lock-queued = Will lock “{ $name }” when transfers finish
drive-eject-queue-aborted = “{ $name }” was not ejected because a transfer did not finish
drive-lock-queue-aborted = “{ $name }” was not locked because a transfer did not finish
applications = Applications
appimage-management = AppImage Management
appimage-management-description = Integrate AppImages in the Applications folder into the launcher
install-to-applications = Install to Applications
install-and-run = Install and Run
run-once = Run Once
open-appimage-title = Run “{ $name }”?
open-appimage-body = Install “{ $name }” into { $folder } to add it to your application launcher, or run it once from its current location.
uninstall-appimage-menu = Uninstall…
uninstall-appimage = Uninstall
uninstall-appimage-title = Uninstall “{ $name }”?
uninstall-appimage-body = “{ $name }” will be moved to Trash and its application launcher entry will be removed.
installed-appimage-name = Installed “{ $name }”
uninstalled-appimage-name = Uninstalled “{ $name }”
appimage-settings-menu = Settings…
appimage-settings-title = “{ $name }” Settings
appimage-updates-section = Updates
appimage-update-url = Update URL
appimage-asset-filter = Asset Filter
appimage-auto-update = Auto-update
appimage-auto-update-description = Check daily over unmetered networks and install updates automatically
appimage-current-version = Version { $version }
appimage-version-unknown = Not Checked Yet
appimage-detected-update-source = Detected from embedded AppImage metadata
appimage-checking-updates = Checking for updates…
appimage-up-to-date = Up to date
appimage-up-to-date-version = Up to date ({ $version })
appimage-update-available = Update available: { $version }
appimage-updating = Downloading and verifying update…
appimage-updated-to = Updated to { $version }
appimage-check-for-updates = Check for Updates
appimage-update-now = Update Now
appimage-launch-section = Launch
appimage-launch-args = Launch Arguments
appimage-env-vars = Environment Variables
appimage-error-https-only = Update URL must start with https://.
appimage-error-invalid-url = Enter a valid HTTPS update URL.
appimage-error-invalid-args = Launch arguments contain an unclosed quote or invalid character.
appimage-error-invalid-env = Environment variables must be KEY=value entries with valid variable names.
appimage-update-error-redirects = Too many redirects while checking for updates.
appimage-update-error-network = Could not reach the update server: { $detail }.
appimage-update-error-not-found = No release was found at this update URL (HTTP 404).
appimage-update-error-http = Update server returned HTTP { $status }.
appimage-update-error-too-large = Update response exceeded the maximum allowed size.
appimage-update-error-metadata = Could not read release information from the update server.
appimage-update-error-no-asset = No matching AppImage was found in the latest release.
appimage-update-error-invalid-file = Downloaded file is not a valid Type 2 AppImage.
appimage-update-error-wrong-arch = Downloaded AppImage does not match this CPU architecture.
appimage-update-error-checksum = SHA-256 checksum verification failed for the downloaded update.
appimage-update-error-io = Could not install the update: { $detail }.
appimage-updated-notification-title = Updated “{ $name }”
appimage-updated-notification-body = Updated to { $version }. The previous version was moved to Trash.
send-to-device = Send to Device
send-to-device-unavailable = Could not send to “{ $device }”: Connectivity is unavailable.
send-to-device-no-local-files = Only local files and folders can be sent to a device.
send-to-device-failed = Could not send to “{ $device }”: { $detail }
file-chooser = File Chooser
