# File operations

Copy, move, trash, delete, rename, new folder and document, extract and compress all run
as jobs, each on a thread of its own, which asks the window its questions and waits for
the answers. The button at the bottom of the sidebar
shows one pie per running job and opens a list with a progress bar, a detail line and a
stop button for each. Detail lines look like "12.3 MB of 210.0 MB, 4 seconds left
(52.1 MB/s)" once a job has run for a second; finished jobs linger for three seconds.
A copy, move, extraction or archive that lands in a folder other than the one on screen
ends with a toast whose "Open Folder" goes there and selects what arrived; one that lands
in the folder on screen only gets a toast when it took three seconds or more.

What an operation leaves in the folder on screen — a paste, a drop, a new folder or
document, a rename, a link, "Extract Here", a new archive, and what an undo or a redo
brings back — is selected when the job ends, as long as the window is still in that
folder and nothing else has been selected there in the meantime; the keyboard goes along,
unless you are typing in the path bar or the search box. When the selected items go away
instead, trashed, deleted or moved elsewhere by Spiral or by another program, the item
that took their place is selected, or the last one if they were at the end, and it has
the keyboard, so the arrow keys carry on from there. A selected file that is renamed, or
changed by another program (its permissions, a tag, a save over it), stays selected, and
so does everything else selected around it; a folder unfolded in the list stays unfolded.

Folders on screen follow what happens in them through a monitor of the folder, and what
Spiral's own operations do reaches them even where the location cannot be watched, as on
some network shares. Search results follow what an operation renames, moves or takes
away. When the folder on screen is renamed or moved the view goes along with it; when it
is deleted or trashed, the view goes up to the nearest folder that is still there.

A copy counts its sources first, so the total is known before the rate clock starts, and
then goes by bytes; a single file is copied in chunks with `copy_file_range`, counted as
they go, for a copy and for a move between filesystems alike. What is skipped counts for what it weighed, so a job
that finishes has reached its total, and an item that turns out to be larger than the
counting pass found is part of the total by the time it is gone past.

A move within one filesystem is a rename of each item, however much it holds, so nothing
is counted first and the bar goes by the items the job was given: walking a large tree
would take longer than moving it. A folder that has to be merged item by item after all is
counted where it is met. Deletes, permissions, trashing, restoring, renaming and linking
go by items as well, all being as quick over a large file as over an empty one. The clock
stops while a question of the job is on screen, so an answer slept on does not leave the
rest of the run with a rate of nothing.

## Copy and move

Symlinks are copied as symlinks, and permissions, times and extended attributes go with
each copy. A move tries a rename first; across filesystems a rename is refused, and the job
copies the tree and deletes sources one by one as they arrive, so an interrupted move never
leaves half a tree deleted.

Copying a folder into itself is refused. Moving something into the folder it is already
in does nothing. Copying into the same folder produces `name (copy).ext`, then
`name (copy 2).ext`.

If the destination exists you get a dialog with Replace (Merge for folders), Skip, Rename
and Cancel, with both sides shown with size and date. "Apply this action to all files
and folders" remembers Replace or Skip for the rest of the job. Read and write errors ask
Cancel, Retry or Skip.

## Trash

Files land in the freedesktop trash of their own filesystem, as the specification has it,
and appear in `trash:///`. Where trashing is not possible the job offers to
delete permanently instead. Permanent deletion always asks, is recursive, and cannot be
undone. "Empty Trash" is in the folder menu inside Trash and in the menu of the sidebar's Trash entry.

## Names

Rename (F2) selects the part before the extension. Names may not be empty, contain `/`,
be `.` or `..`, or already exist; a leading dot gets a warning. New documents are called
"Untitled Document".

## Undo

Ctrl+Z, the menu, or the Undo button on the toast shown after trashing. One level. Undoing a copy, extraction, archive
or new folder deletes what was created; a move moves back, and a new folder made of a
selection gives the items back and goes; a trash restores from
`trash:///` to the original place, recreating a missing parent folder and picking the
most recently trashed item if several match; a rename renames back. Permanent deletion
is the one thing that cannot be undone. Redo exists for moves, renames and restores.

Undo acts on what actually happened, not on what was asked: items skipped in the conflict
dialog or left behind by a cancel are not touched.

## Cancel and close

Stop aborts at the next await; a file being written at that moment is removed. Archive
tools are killed and their working directory deleted.

Running jobs keep the application alive, so closing every window while a copy is going
does not stop it. Active operations from both the file manager and desktop process are
reported over `io.github.meridian_de.Transfers` so the dock's Transfers applet can show
progress and offer inline cancellation or reopening the window. When no dock applet is
showing transfers, a notification counts the operations still running, and its "Show
Details" opens the main window where the sidebar footer lists progress; when the last one
ends another says they are all done, and one that fails says what went wrong. Dialogs a
job needs open a fresh window if none is left, and starting `spiral` again opens the main
window.
