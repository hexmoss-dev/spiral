# Thumbnails

Spiral uses the freedesktop thumbnail cache, `~/.cache/thumbnails/large`, so thumbnails
made by other programs are reused and the ones Spiral makes are usable elsewhere. Only the
256 px "large" size is generated. The "Show Thumbnails" preference limits this to local
files, all files, or none. What is in the trash counts as local: it is a file on the disk
under another name, and its thumbnail is that file's.

## How one gets made

A thumbnail is only ever asked for once the cell holding it comes into the window: the grid
and the list build a cell as it scrolls into view, and that is when its file's thumbnail is
asked for. A cell built again, as the folder is read again or opened in another window,
asks nothing more: the answer is kept, for the last 4096 files, and a folder read again
keeps the thumbnails of the files that did not change.

Pictures larger than `thumbnail-limit` (50 MB by default) are left with their icon: reading
one costs time and memory out of proportion to a thumbnail. Video and sound are not weighed
that way, because their thumbnailers read a frame rather than the whole file, and a
thumbnail that already exists is shown whatever the size of the file.

A file's thumbnail is looked up in the on-disk cache first, then generated. The lookup
hashes the file's URI, looks for that name under `xx-large`, `x-large`, `large`,
`normal` and its own `fail/spiral` directory, and accepts what it finds if the PNG's
`Thumb::MTime` text chunk names the time the file last changed; one made before the file
was written again is made anew. The lookup reads the head of a few files, and it is done
for the rows actually shown, never for every file of a folder as it is listed. A file that
defeats a thumbnailer has a note left under `fail/spiral`, so the next run does not try it
again. The notes other programs leave in their own directories under `fail/` are not
read: they draw with other tools, and a file one of them gave up on before a codec was
installed is not one this one cannot draw; writing the file again makes the note stale, as
it carries the time the file was last changed. No note is left for a thumbnailer that ran
out of time or could not be started: a machine busy with other decoders or a helper not
installed yet say nothing about the file, and it is asked about again on the next visit.
Nor is anything kept in the cache, thumbnail or note, for a file written this second or the
one before, or changed while it was drawn: one still being written is drawn from part of
it, and the time it carries is usually the second the finished file keeps, so either would
stand for the finished file. What was drawn of a file as its row says is shown from a
private folder of Spiral's own, and it is drawn again once the file has been read again.

For generation, the pictures the bundled `spiral-thumbnailer` decodes (PNG, JPEG, GIF,
WebP, BMP, ICO and TIFF) and AppImages go to it first: it needs nothing installed beside it.
It scales the picture to fit and applies the EXIF orientation. Then the system
`.thumbnailer` entries under `~/.local/share/thumbnailers` and `XDG_DATA_DIRS` are asked;
an entry matches if its MIME type equals or is a supertype of the file's, and its
`TryExec` has to be in `PATH`. Where several entries claim a type, the user's come before
the system's and within a directory they are taken by file name, so the choice is the same
on every machine; they are tried in that order, and one that fails or hangs on a file hands
it to the next. A file no entry claims, and that is neither a picture the helper decodes
nor an AppImage, gets no thumbnail. The helper is a separate program because it is a
decoder: it is sandboxed like any other thumbnailer. A thumbnail found in the cache is
decoded by the compositor's picture loader, a process of its own that gives up files, the
network and every system call decoding does not need before it reads a byte, never in
Spiral: the cache holds what thumbnailers wrote, Spiral's and other programs', and one
taken over by the file it read could have written anything. The details panel asks the
same helper, in the same sandbox, what a photo, a recording, a video or a document says
about itself.

The answers kept in memory are keyed by path, modification time and size. The size is part
of it because a file another program is still writing is seen empty first, and the verdict
taken from that snapshot would otherwise stand whenever the empty file and the finished one
share a modification second.

A thumbnailer runs behind the window in both queues: nice 10 for the processor and the idle
class for the disk. Eight decoders at once would otherwise take the machine over, and the
window they are drawing into is the thing that stops answering.

Thumbnailers run a few at a time, one fewer than the machine has cores, at least two and at
most eight. Where several are waiting, those whose cells were built last go first, as they
are what is on screen now, and among them the row nearest the top of the folder, so a
screenful fills the way it is read. Past 512 waiting, those asked for longest ago are
forgotten, so scrolling through a folder of thousands leaves no queue of rows long gone; a
forgotten row asks again if it is shown again. One that takes longer than twenty seconds
is killed, so a file that hangs a decoder costs one thumbnail rather than every thumbnail
after it. The PDF previewer is bounded the same way.

Thumbnailers write plain PNGs, but a cached thumbnail only counts as valid if the PNG
carries `Thumb::URI` and `Thumb::MTime` text chunks. A thumbnailer that wrote them itself is
left as it is; one that did not has them written into the file as text chunks, which is a
read and a write rather than a decode and an encode; a file that is not a PNG they can go
into is not taken. Otherwise every start would regenerate everything. Output goes to a
temporary name and is renamed into place.

`spiral-odf.thumbnailer`, installed with the rest, is an ordinary thumbnailer entry that
pulls the preview OpenDocument files embed, using `unzip`.

An AppImage shows the icon it carries. It is never run to ask for it, since that would run
a program that was only downloaded. The bundled helper finds where the SquashFS image
starts from the ELF header of the runtime in front of it, has `unsquashfs` stream
`.DirIcon` out of the image, and draws that; both run in the sandbox below, and an icon
over 16 MB is refused. Only the SquashFS kind of AppImage is read, not the old ISO 9660
one. Without `unsquashfs` AppImages keep the icon of their type, and no note is left, so
installing it brings their icons. This is not a thumbnailer entry for other programs to
use: not all of them run thumbnailers in a sandbox.

## Sandbox

Every thumbnailer runs inside bubblewrap with `/usr` read-only, fontconfig directories
visible, the input file bound read-only, a private output directory bound read-write, a
fresh `/tmp`, no network, a cleared environment, and a seccomp filter.
In the filter, namespace, mount, ptrace, module,
kexec, io_uring and similar system calls fail with EPERM, `clone` with `CLONE_NEWUSER` is
refused, and `clone3` returns ENOSYS so libc falls back to `clone`. The exact list is in
`src/sandbox.rs`.

`~/.local/share/icons` is visible read-only as well, at `/tmp/.local/share/icons` where
the home the thumbnailer is given points, so a launcher whose icon is installed for the
user alone gets its icon as a thumbnail. A thumbnailer taken over by its file could list
which icons are there, with no way to send the list anywhere.

A thumbnailer that crashes or misbehaves is confined to that sandbox. What it leaves in
the output directory is not trusted either: the PNG is read back only if it is a regular
file, not a link or a pipe, under 32 MB and starting like a PNG, and it is copied into a
file Spiral creates rather than moved into the cache. A thumbnailer taken over by the
file it was reading could otherwise leave a link to one of the user's files, for Spiral
to write the thumbnail's text chunks through. The preview's tools are read back the same
way. `bwrap` is required,
and so is the filter: without either no thumbnail is generated at all, and a filter that
could not be built in full counts as none. Spiral tries the sandbox once at startup and
says what is wrong with it if anything is, so a system with `bwrap` missing or with user
namespaces turned off gives a reason rather than empty icons. There is
no unsandboxed path, because the input is a file the reader did not write.

## Debugging

    RUST_LOG=spiral_core=debug spiral ~/Pictures

logs the thumbnailers found, and every failed run with its stderr.
