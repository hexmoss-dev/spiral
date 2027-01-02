# Polskie tłumaczenie Spiral.

grid-view = Widok siatki
list-view = Widok listy
column-view = Widok kolumn
name = Nazwa
size = Rozmiar
type = Typ
modified = Zmodyfikowano
trashed = W koszu
custom = Własny
red = Czerwony
orange = Pomarańczowy
yellow = Żółty
green = Zielony
blue = Niebieski
purple = Fioletowy
grey = Szary
none = Brak
folder-names-cannot-contain = Nazwy folderów nie mogą zawierać znaku „/”.
file-names-cannot-contain = Nazwy plików nie mogą zawierać znaku „/”.
a-folder-cannot-be-called-name = Folder nie może nazywać się „{ $name }”.
a-file-cannot-be-called-name = Plik nie może nazywać się „{ $name }”.
folder-name-is-too-long = Nazwa folderu jest zbyt długa.
file-name-is-too-long = Nazwa pliku jest zbyt długa.
folders-with-at-the-beginning-of = Foldery zaczynające się od „.” są ukryte.
files-with-at-the-beginning-of = Pliki zaczynające się od „.” są ukryte.
# goes into duplicate names, as in “report (copy).pdf”.
copy = kopia
computer = Komputer
system = System
size-volume = Wolumin { $size }
volume = Wolumin
device-is-not-mounted = Urządzenie nie jest zamontowane.
home = Katalog domowy
file-system = System plików
trash = Kosz
recent = Ostatnie
favorites = Ulubione
folder = Folder
broken-link = Uszkodzone dowiązanie
accessed = Ostatni dostęp
created = Utworzono
owner = Właściciel
group = Grupa
permissions = Uprawnienia
date-modified = Data modyfikacji
mime-type = Typ MIME
image = Obraz
video = Wideo
audio = Dźwięk
plain-text = Zwykły tekst
markdown-document = Dokument Markdown
html-document = Dokument HTML
rust-source = Kod źródłowy Rust
python-script = Skrypt Pythona
pdf-document = Dokument PDF
zip-archive = Archiwum ZIP
tar-archive = Archiwum Tar
gzip-tar-archive = Archiwum Tar Gzip
xz-tar-archive = Archiwum Tar XZ
zstandard-tar-archive = Archiwum Tar Zstandard
n-7-zip-archive = Archiwum 7-Zip
appimage = AppImage
program = Program
desktop-entry = Aktywator
json-document = Dokument JSON
toml-document = Dokument TOML
binary-file = Plik binarny
count-item =
    { $count ->
        [one] { $count } element
        [few] { $count } elementy
        [many] { $count } elementów
       *[other] { $count } elementu
    }
yesterday = Wczoraj
no-application-is-installed-to-open = Nie zainstalowano aplikacji do otwarcia tego pliku.
renaming-count-file =
    { $count ->
        [one] Zmienianie nazwy { $count } pliku
        [few] Zmienianie nazw { $count } plików
        [many] Zmienianie nazw { $count } plików
       *[other] Zmienianie nazw { $count } pliku
    }
creating-folder-name = Tworzenie folderu „{ $name }”
creating-name = Tworzenie „{ $name }”
saving-pasted-image = Zapisywanie wklejonego obrazu
compressing-to-name = Kompresowanie do „{ $name }”
changing-permissions-in-folder = Zmienianie uprawnień w „{ $folder }”
renamed-to-name = Zmieniono nazwę na „{ $name }”
renamed-count-file =
    { $count ->
        [one] Zmieniono nazwę { $count } pliku
        [few] Zmieniono nazwy { $count } plików
        [many] Zmieniono nazwy { $count } plików
       *[other] Zmieniono nazwy { $count } pliku
    }
created-folder-name = Utworzono folder „{ $name }”
created-name = Utworzono „{ $name }”
changed-permissions-in-folder = Zmieniono uprawnienia w „{ $folder }”
moved-count-file =
    { $count ->
        [one] Przeniesiono { $count } plik
        [few] Przeniesiono { $count } pliki
        [many] Przeniesiono { $count } plików
       *[other] Przeniesiono { $count } pliku
    }
saved-pasted-image = Zapisano wklejony obraz
opens-on-any-system-without-extra = Otwiera się na każdym systemie bez dodatkowego oprogramowania
small-archives-slower-to-create = Małe archiwa, wolniejsze tworzenie
fast-to-create-and-to-extract = Szybkie tworzenie i rozpakowywanie
small-archives-may-need-an-extra = Małe archiwa, do otwarcia może być potrzebny dodatkowy program
widely-supported-larger-archives = Szeroko obsługiwane, większe archiwa
bubblewrap-is-not-installed-so-archive = Program bubblewrap nie jest zainstalowany, więc narzędzi archiwów nie można uruchomić bezpiecznie
extracting-name = Rozpakowywanie „{ $name }”
creating-zip-archives-needs-zip-or = Tworzenie archiwów ZIP wymaga programu zip lub 7-Zip
n-7-zip-is-required-to-create-7z = Do tworzenia archiwów 7z wymagany jest 7-Zip
tar-is-required-to-create-tar = Do tworzenia archiwów tar wymagany jest tar
compressing = Kompresowanie…
cancelled = Anulowano
paused = Wstrzymano
failed = Niepowodzenie
done-of-total = { $done } z { $total }
done-of-total-file =
    { $total ->
        [one] { $done } z { $total } pliku
        [few] { $done } z { $total } plików
        [many] { $done } z { $total } plików
       *[other] { $done } z { $total } pliku
    }
preparing-count-file =
    { $count ->
        [one] Przygotowywanie… { $count } plik
        [few] Przygotowywanie… { $count } pliki
        [many] Przygotowywanie… { $count } plików
       *[other] Przygotowywanie… { $count } pliku
    }
waiting-for-your-answer = Oczekiwanie na Twoją odpowiedź
the-permissions-of-count-item-could =
    { $count ->
        [one] Nie udało się zmienić uprawnień { $count } elementu.
        [few] Nie udało się zmienić uprawnień { $count } elementów.
        [many] Nie udało się zmienić uprawnień { $count } elementów.
       *[other] Nie udało się zmienić uprawnień { $count } elementu.
    }
only-files-folders-and-links-can = Kopiować można tylko pliki, foldery i dowiązania
# name of a symbolic link, as in “Link to report.pdf”.
link-to-name = Dowiązanie do { $name }
# file name given to an image pasted from the clipboard.
pasted-image = Wklejony obraz
enter-a-valid-file-name = Wpisz prawidłową nazwę pliku.
location-does-not-exist = Lokalizacja nie istnieje.
choose = Wybierz
open = Otwórz
save = Zapisz
search-folder = Szukaj w folderze…
enter-location = Wpisz lokalizację…
edit-location = Edytuj lokalizację
back = Wstecz
forward = Dalej
parent-folder = Folder nadrzędny
search = Szukaj
sort = Sortuj
show-hidden-files = Pokaż ukryte pliki
larger-icons = Większe ikony
smaller-icons = Mniejsze ikony
a-z = A–Z
z-a = Z–A
last-modified = Ostatnio zmodyfikowane
first-modified = Najwcześniej zmodyfikowane
places = Miejsca
bookmarks = Zakładki
folder-is-empty = Folder jest pusty
file-name = Nazwa pliku
filter = Filtruj
cancel = Anuluj
clear = Wyczyść
pause = Wstrzymaj
resume = Wznów
new-folder = Nowy folder
a-folder-with-this-name-already = Folder o tej nazwie już istnieje.
folder-name = Nazwa folderu
create = Utwórz
title = Tytuł
author = Autor
pages = Strony
page-size = Rozmiar strony
words = Słowa
slides = Slajdy
artist = Wykonawca
album = Album
album-artist = Wykonawca albumu
track = Ścieżka
year = Rok
genre = Gatunek
dimensions = Wymiary
duration = Czas trwania
taken = Wykonano
camera = Aparat
lens = Obiektyw
exposure = Ekspozycja
audio-tracks = Ścieżki dźwiękowe
subtitles = Napisy
value-mm = { $value } mm
value-s = { $value } s
value-fps = { $value } kl./s
mono = Mono
stereo = Stereo
count-channel =
    { $count ->
        [one] { $count } kanał
        [few] { $count } kanały
        [many] { $count } kanałów
       *[other] { $count } kanału
    }
value-khz = { $value } kHz
value-kbit-s = { $value } kbit/s
value-bit = { $value }-bit
restore = Przywróć
empty-trash = Opróżnij kosz
items-in-trash-can-be-restored = Elementy w koszu można przywrócić lub trwale usunąć.
could-not-open-folder = Nie udało się otworzyć folderu
no-results-found = Nie znaleziono wyników
try-a-different-search-term-or = Spróbuj innego zapytania lub zmień filtry.
trash-is-empty = Kosz jest pusty
no-favorites = Brak ulubionych
star-files-and-folders-to-find = Oznacz pliki i foldery gwiazdką, aby znaleźć je tutaj.
no-recent-files = Brak ostatnich plików
no-tagged-files = Brak oznaczonych plików
anything = Cokolwiek
folders = Foldery
documents = Dokumenty
images = Obrazy
videos = Filmy
pdf = PDF
spreadsheets = Arkusze kalkulacyjne
any-time = Kiedykolwiek
today = Dzisiaj
past-week = Ostatni tydzień
past-month = Ostatni miesiąc
past-year = Ostatni rok
both = Oba
content = Zawartość
location = Lokalizacja
original-location = Oryginalna lokalizacja
trashed-on = Przeniesiono do kosza
collapse = Zwiń
expand = Rozwiń
favorite = Ulubiony
this-computer = Ten komputer
removable-drives = Dyski wymienne
network = Sieć
hide-hidden-drives = Ukryj ukryte dyski
show-count-hidden-drive =
    { $count ->
        [one] Pokaż { $count } ukryty dysk
        [few] Pokaż { $count } ukryte dyski
        [many] Pokaż { $count } ukrytych dysków
       *[other] Pokaż { $count } ukrytego dysku
    }
no-drives-found = Nie znaleziono dysków
free-free-of-total = { $free } wolne z { $total }
free-room = { $free } wolne
locked-click-to-unlock = Zablokowany: kliknij, aby odblokować
not-mounted-click-to-mount = Niezamontowany: kliknij, aby zamontować
eject = Wysuń
desktop = Pulpit
root = Katalog główny
devices = Urządzenia
tags = Etykiety
nothing-was-trashed-or-deleted = Nic nie przeniesiono do kosza ani nie usunięto
retry = Ponów
skip = Pomiń
this-location-does-not-support-trashing = Ta lokalizacja nie obsługuje kosza. Usunąć trwale wraz ze wszystkimi innymi elementami, których nie można przenieść do kosza?
this-location-does-not-support-trashing-delete = Ta lokalizacja nie obsługuje kosza. Usunąć trwale?
cannot-move-name-to-trash = Nie można przenieść „{ $name }” do kosza
delete-permanently = Usuń trwale
you-cannot-move-a-folder-into = Nie można przenieść folderu do samego siebie.
you-cannot-copy-a-folder-into = Nie można skopiować folderu do samego siebie.
the-destination-folder-is-inside-the = Folder docelowy znajduje się wewnątrz folderu źródłowego.
ok = OK
enter-password = Wpisz hasło
name-is-password-protected = „{ $name }” jest chroniony hasłem
program-takes-the-password-on-its = Program { $program } otrzymuje hasło w wierszu poleceń, skąd inne programy mogą je odczytać podczas działania. Po zainstalowaniu 7-Zip hasło jest przekazywane prywatnie.
extract = Rozpakuj
merging-will-ask-for-confirmation-before = Scalenie poprosi o potwierdzenie przed zastąpieniem plików powodujących konflikt w folderze.
another-file-with-the-same-name = Inny plik o tej samej nazwie już istnieje w „{ $folder }”. Zastąpienie nadpisze jego zawartość.
original-folder = Oryginalny folder
merge-with = Scal z
original-file = Oryginalny plik
replace-with = Zastąp przez
select-a-new-name-for-the = Wybierz nową nazwę docelową
reset = Resetuj
apply-this-action-to-all-files = Zastosuj tę czynność do wszystkich plików i folderów
rename = Zmień nazwę
merge = Scal
replace = Zastąp
size-size = Rozmiar: { $size }
last-modified-date = Ostatnia modyfikacja: { $date }
show-file-operations = Pokaż operacje na plikach
undo = Cofnij
show = Pokaż
a-file-with-this-name-already = Plik o tej nazwie już istnieje.
new-file = Nowy plik
an-item-with-this-name-already = Element o tej nazwie już istnieje.
find-replace = Znajdź i zamień
add-text = Dodaj tekst
numbering = Numeracja
find = Znajdź
text = Tekst
append-before-extension = Dodaj przed rozszerzeniem
prefix = Prefiks
start-at = Zacznij od
digits = Cyfry
preview = Podgląd
batch-rename = Zbiorcza zmiana nazw
archive = Archiwum
archive-name = Nazwa archiwum
format = Format
compress = Kompresuj
copy-to-folder = Kopiuj do folderu
copy-here = Kopiuj tutaj
move-to-folder = Przenieś do folderu
move-here = Przenieś tutaj
link-here = Utwórz dowiązanie tutaj
extract-to-folder = Rozpakuj do folderu
extract-here = Rozpakuj tutaj
up = W górę
name-will-be-permanently-deleted-and = „{ $name }” zostanie trwale usunięty i nie będzie można go odzyskać.
count-item-will-be-permanently-deleted =
    { $count ->
        [one] { $count } element zostanie trwale usunięty i nie będzie można go odzyskać.
        [few] { $count } elementy zostaną trwale usunięte i nie będzie można ich odzyskać.
        [many] { $count } elementów zostanie trwale usuniętych i nie będzie można ich odzyskać.
       *[other] { $count } elementu zostanie trwale usuniętego i nie będzie można go odzyskać.
    }
delete-permanently-2 = Usunąć trwale?
delete = Usuń
empty-trash-2 = Opróżnić kosz?
all-items-in-the-trash-will = Wszystkie elementy w koszu zostaną trwale usunięte.
run-program = Uruchomić program?
name-is-not-marked-as-executable = „{ $name }” nie jest oznaczony jako wykonywalny. Nadać uprawnienie wykonania i uruchomić?
it-runs-command = Uruchamia: { $command }
run = Uruchom
default = Domyślne
no-applications-found = Nie znaleziono aplikacji
filter-applications = Filtruj aplikacje…
show-all-applications = Pokaż wszystkie aplikacje
always-use-for-this-file-type = Zawsze używaj dla tego typu plików
open-with = Otwórz za pomocą
enter-the-passphrase-to-unlock-name = Wpisz hasło, aby odblokować „{ $name }”.
passphrase = Hasło
unlock-drive = Odblokuj dysk
unlock = Odblokuj
lock = Zablokuj
star = Oznacz gwiazdką
visible-columns = Widoczne kolumny
first = Pierwsza
second = Druga
third = Trzecia
captions-are-shown-under-file-names = Podpisy są wyświetlane pod nazwami plików w widoku siatki.
captions = Podpisy
pattern = Wzorzec
select-items-matching = Wybierz pasujące elementy
select = Wybierz
local-files-only = Tylko pliki lokalne
always = Zawsze
never = Nigdy
display = Wyświetlanie
sort-folders-before-files = Sortuj foldery przed plikami
expandable-folders-in-list-view = Rozwijane foldery w widoku listy
remember-view-per-folder = Zapamiętaj widok dla każdego folderu
open-media-folders-in-grid-view = Otwieraj foldery multimediów w widoku siatki
formatting = Formatowanie
file-sizes = Rozmiary plików
decimal-1000 = Dziesiętne (1000)
binary-1024 = Binarne (1024)
dates = Daty
relative = Względne
full = Pełne
sidebar = Pasek boczny
show-file-system = Pokaż system plików
show-favorites = Pokaż ulubione
show-computer-page = Pokaż stronę Komputer
computer-system-summary = Podsumowanie systemu
start-new-windows-at = Otwieraj nowe okna w
colour-tags = Etykiety kolorów
interaction = Interakcja
open-items-with = Otwieraj elementy przez
double-click = Podwójne kliknięcie
single-click = Pojedyncze kliknięcie
ask-on-drag-and-drop = Pytaj przy przeciąganiu i upuszczaniu
performance = Wydajność
thumbnails = Miniatury
maximum-thumbnail-size-mb = Maksymalny rozmiar miniatury (MB)
count-items-in-folders = Zliczaj elementy w folderach
search-in-subfolders = Szukaj w podfolderach
context-menu = Menu kontekstowe
create-link = Utwórz dowiązanie
open-in-new-tab = Otwórz w nowej karcie
open-in-new-window = Otwórz w nowym oknie
copy-to = Kopiuj do…
move-to = Przenieś do…
application-actions = Akcje aplikacji
application-actions-description = Akcje dodawane do menu kontekstowego plików przez inne aplikacje.
layout = Układ
arrangement = Rozmieszczenie
align-to-grid = Wyrównaj do siatki
free = Dowolne
sorted = Posortowane
alignment = Wyrównanie
right = Do prawej
left = Do lewej
icon-size = Rozmiar ikon
icon-spacing = Odstęp ikon
show-captions = Pokaż podpisy
items = Elementy
home-folder = Folder domowy
mounted-drives = Zamontowane dyski
show-on-every-display = Pokaż na każdym ekranie
preferences = Preferencje
views = Widoki
behaviour = Zachowanie
general = Ogólne
calculating = Obliczanie…
list-files-only = Tylko wyświetlanie listy plików
access-files = Dostęp do plików
create-and-delete-files = Tworzenie i usuwanie plików
read-only = Tylko do odczytu
read-and-write = Odczyt i zapis
others = Inni
executable = Wykonywalny
allow-running-as-a-program = Zezwalaj na uruchamianie jako programu
you-are-not-the-owner-so = Nie jesteś właścicielem, więc nie możesz zmienić tych uprawnień.
change-permissions-for-enclosed-files = Zmień uprawnienia dla zawartych plików…
properties = Właściwości
unchanged = Bez zmian
change-permissions-for-enclosed-files-2 = Zmień uprawnienia dla zawartych plików
change = Zmień
for-name-and-everything-in-it = Dla „{ $name }” i całej jego zawartości.
files = Pliki
previous-page = Poprzednia strona
next-page = Następna strona
zoom-out = Pomniejsz
zoom-in = Powiększ
fit = Dopasuj
fit-to-window = Dopasuj do okna
open-in-terminal = Otwórz w terminalu
open-item-location = Otwórz lokalizację elementu
open-item-location-in-new-tab = Otwórz lokalizację w nowej karcie
open-with-2 = Otwórz za pomocą…
run-as-a-program = Uruchom jako program
cut = Wytnij
copy-2 = Kopiuj
copy-to-other-pane = Kopiuj do drugiego panelu
move-to-other-pane = Przenieś do drugiego panelu
paste-into-folder = Wklej do folderu
extract-to = Rozpakuj do…
new-folder-with-selection = Nowy folder z zaznaczeniem…
compress-2 = Kompresuj…
add-to-favorites = Dodaj do ulubionych
remove-from-favorites = Usuń z ulubionych
restore-from-trash = Przywróć z kosza
rename-2 = Zmień nazwę…
move-to-trash = Przenieś do kosza
delete-permanently-3 = Usuń trwale…
delete-from-trash = Usuń z kosza…
unmount = Odmontuj
new-folder-2 = Nowy folder…
new-document = Nowy dokument…
new-document-2 = Nowy dokument
paste = Wklej
paste-as-link = Wklej jako dowiązanie
select-all = Zaznacz wszystko
add-to-bookmarks = Dodaj do zakładek
empty-document = Pusty dokument
remove-bookmark = Usuń zakładkę
show-in-sidebar = Pokaż na pasku bocznym
hide-from-sidebar = Ukryj na pasku bocznym
show-hidden-places = Pokaż ukryte miejsca
copy-location = Kopiuj lokalizację
move-tab-left = Przenieś kartę w lewo
move-tab-right = Przenieś kartę w prawo
move-tab-to-new-window = Przenieś kartę do nowego okna
close-other-tabs = Zamknij inne karty
close-tab = Zamknij kartę
show-all-tabs = Pokaż wszystkie karty
all-tabs = Wszystkie karty
close-window = Zamknij okno
next-tab = Następna karta
previous-tab = Poprzednia karta
invert-selection = Odwróć zaznaczenie
mount = Zamontuj
show-on-computer-page = Pokaż na stronie Komputer
hide-from-computer-page = Ukryj na stronie Komputer
count-selected =
    { $count ->
        [one] Zaznaczono { $count }
        [few] Zaznaczono { $count }
        [many] Zaznaczono { $count }
       *[other] Zaznaczono { $count }
    }
selection-mode = Tryb zaznaczania
done = Gotowe
search-files = Szukaj plików…
card-view = Widok kart
operations-percent = Operacje ({ $percent }%)
view = Widok
file = Plik
edit = Edycja
go = Przejdź
window = Okno
details = Szczegóły
split-view = Widok podzielony
switch-pane = Przełącz panel
grid = Siatka
list = Lista
columns = Kolumny
normal-size = Rozmiar zwykły
visible-columns-2 = Widoczne kolumny…
captions-2 = Podpisy…
new-tab = Nowa karta
navigation = Nawigacja
reload = Odśwież
windows-tabs = Okna i karty
new-window = Nowe okno
reopen-closed-tab = Otwórz ponownie zamkniętą kartę
quick-preview = Szybki podgląd
redo = Ponów
could-not-change-the-permissions = Nie udało się zmienić uprawnień
drive-ejected = Dysk wysunięty
drive-locked = „{ $name }” zablokowany
untitled-document = Dokument bez tytułu
count-item-selected =
    { $count ->
        [one] Zaznaczono { $count } element
        [few] Zaznaczono { $count } elementy
        [many] Zaznaczono { $count } elementów
       *[other] Zaznaczono { $count } elementu
    }
link-target = Cel dowiązania
moving-name-to-folder = Przenoszenie „{ $name }” do „{ $folder }”
moving-count-file-to-folder =
    { $count ->
        [one] Przenoszenie { $count } pliku do „{ $folder }”
        [few] Przenoszenie { $count } plików do „{ $folder }”
        [many] Przenoszenie { $count } plików do „{ $folder }”
       *[other] Przenoszenie { $count } pliku do „{ $folder }”
    }
copying-name-to-folder = Kopiowanie „{ $name }” do „{ $folder }”
copying-count-file-to-folder =
    { $count ->
        [one] Kopiowanie { $count } pliku do „{ $folder }”
        [few] Kopiowanie { $count } plików do „{ $folder }”
        [many] Kopiowanie { $count } plików do „{ $folder }”
       *[other] Kopiowanie { $count } pliku do „{ $folder }”
    }
moving-name-to-trash = Przenoszenie „{ $name }” do kosza
moving-count-file-to-trash =
    { $count ->
        [one] Przenoszenie { $count } pliku do kosza
        [few] Przenoszenie { $count } plików do kosza
        [many] Przenoszenie { $count } plików do kosza
       *[other] Przenoszenie { $count } pliku do kosza
    }
deleting-name = Usuwanie „{ $name }”
deleting-count-file =
    { $count ->
        [one] Usuwanie { $count } pliku
        [few] Usuwanie { $count } plików
        [many] Usuwanie { $count } plików
       *[other] Usuwanie { $count } pliku
    }
restoring-name = Przywracanie „{ $name }”
restoring-count-file =
    { $count ->
        [one] Przywracanie { $count } pliku
        [few] Przywracanie { $count } plików
        [many] Przywracanie { $count } plików
       *[other] Przywracanie { $count } pliku
    }
extracting-count-archive =
    { $count ->
        [one] Rozpakowywanie { $count } archiwum
        [few] Rozpakowywanie { $count } archiwów
        [many] Rozpakowywanie { $count } archiwów
       *[other] Rozpakowywanie { $count } archiwum
    }
creating-link-to-name = Tworzenie dowiązania do „{ $name }”
creating-count-link =
    { $count ->
        [one] Tworzenie { $count } dowiązania
        [few] Tworzenie { $count } dowiązań
        [many] Tworzenie { $count } dowiązań
       *[other] Tworzenie { $count } dowiązania
    }
moved-name = Przeniesiono „{ $name }”
copied-name = Skopiowano „{ $name }”
copied-count-file =
    { $count ->
        [one] Skopiowano { $count } plik
        [few] Skopiowano { $count } pliki
        [many] Skopiowano { $count } plików
       *[other] Skopiowano { $count } pliku
    }
moved-name-to-trash = Przeniesiono „{ $name }” do kosza
moved-count-file-to-trash =
    { $count ->
        [one] Przeniesiono { $count } plik do kosza
        [few] Przeniesiono { $count } pliki do kosza
        [many] Przeniesiono { $count } plików do kosza
       *[other] Przeniesiono { $count } pliku do kosza
    }
deleted-name = Usunięto „{ $name }”
deleted-count-file =
    { $count ->
        [one] Usunięto { $count } plik
        [few] Usunięto { $count } pliki
        [many] Usunięto { $count } plików
       *[other] Usunięto { $count } pliku
    }
restored-name = Przywrócono „{ $name }”
restored-count-file =
    { $count ->
        [one] Przywrócono { $count } plik
        [few] Przywrócono { $count } pliki
        [many] Przywrócono { $count } plików
       *[other] Przywrócono { $count } pliku
    }
extracted-name = Rozpakowano „{ $name }”
extracted-count-archive =
    { $count ->
        [one] Rozpakowano { $count } archiwum
        [few] Rozpakowano { $count } archiwa
        [many] Rozpakowano { $count } archiwów
       *[other] Rozpakowano { $count } archiwum
    }
created-link-to-name = Utworzono dowiązanie do „{ $name }”
created-count-link =
    { $count ->
        [one] Utworzono { $count } dowiązanie
        [few] Utworzono { $count } dowiązania
        [many] Utworzono { $count } dowiązań
       *[other] Utworzono { $count } dowiązania
    }
renaming-name-to-new-name = Zmienianie nazwy „{ $name }” na „{ $new_name }”
count-second =
    { $count ->
        [one] { $count } sekunda
        [few] { $count } sekundy
        [many] { $count } sekund
       *[other] { $count } sekundy
    }
count-minute =
    { $count ->
        [one] { $count } minuta
        [few] { $count } minuty
        [many] { $count } minut
       *[other] { $count } minuty
    }
count-hour =
    { $count ->
        [one] { $count } godzina
        [few] { $count } godziny
        [many] { $count } godzin
       *[other] { $count } godziny
    }
cannot-extract-name-install-programs = Nie można rozpakować „{ $name }”: zainstaluj { $programs }
done-time-left-rate-s = { $done }, pozostało { $time } ({ $rate }/s)
number-of-total = { $number } z { $total }
error-while-trashing-name = Błąd podczas przenoszenia „{ $name }” do kosza
error-while-moving-name = Błąd podczas przenoszenia „{ $name }”
error-while-copying-name = Błąd podczas kopiowania „{ $name }”
error-while-deleting-name = Błąd podczas usuwania „{ $name }”
error-while-renaming-name = Błąd podczas zmiany nazwy „{ $name }”
merge-folder-name = Scalić folder „{ $name }”?
replace-file-name = Zastąpić plik „{ $name }”?
a-file-named-name-exists-in-folder = Plik o tej nazwie już znajduje się w „{ $folder }”. Zastąpienie nadpisze jego zawartość.
replace-count-files =
    { $count ->
        [one] Zastąpić { $count } plik?
        [few] Zastąpić { $count } pliki?
        [many] Zastąpić { $count } plików?
       *[other] Zastąpić { $count } pliku?
    }
files-with-these-names-exist-in-folder = Pliki o tych nazwach już znajdują się w „{ $folder }”. Zastąpienie nadpisze ich zawartość.
cut-count-item =
    { $count ->
        [one] Wycięto { $count } element
        [few] Wycięto { $count } elementy
        [many] Wycięto { $count } elementów
       *[other] Wycięto { $count } elementu
    }
copied-count-item =
    { $count ->
        [one] Skopiowano { $count } element
        [few] Skopiowano { $count } elementy
        [many] Skopiowano { $count } elementów
       *[other] Skopiowano { $count } elementu
    }
new-tag = Nowa etykieta
new-tag-2 = Nowa etykieta…
add = Dodaj
custom-2 = Własny…
tag-colour = Kolor etykiety
remove = Usuń
remove-2 = Usuń…
remove-tag-name = Usunąć etykietę „{ $name }”?
no-file-carries-it = Żaden plik jej nie ma.
it-will-be-taken-off-the =
    { $count ->
        [one] Zostanie usunięta z { $count } pliku, który ją nosi.
        [few] Zostanie usunięta z { $count } plików, które ją noszą.
        [many] Zostanie usunięta z { $count } plików, które ją noszą.
       *[other] Zostanie usunięta z { $count } pliku, który ją nosi.
    }
could-not-tag-name = Nie udało się oznaczyć „{ $name }”
change-icon = Zmień ikonę…
reset-icon = Przywróć ikonę
select-custom-icon = Wybierz własną ikonę
could-not-change-icon = Nie udało się zmienić ikony
could-not-paste-image = Nie udało się wkleić obrazu
disk = Dysk
usage = Użycie
used = Zajęte
capacity = Pojemność
label = Etykieta
mounted-at = Zamontowano w
device = Urządzenie
subvolume = Podwolumin
compression = Kompresja
access = Dostęp
encryption = Szyfrowanie
drive = Napęd
model = Model
partition-table = Tablica partycji
partition = Partycja
open-in-disks = Otwórz w Dyski
nvme = NVMe
optical-drive = Napęd optyczny
sd-card = Karta SD
usb-flash-drive = Pamięć USB
usb-drive = Dysk USB
hdd = Dysk twardy
ssd = SSD
arrange-icons = Rozmieść ikony
in-a-grid = Na siatce
by-sort-order = Według kolejności sortowania
anywhere = Dowolnie
sort-by = Sortuj według
reversed-order = Odwrócona kolejność
sort-now = Sortuj teraz
desktop-settings = Ustawienia pulpitu…
terminal = Terminal
automatic = Automatycznie
sort-order = Kolejność sortowania
main-display = Główny ekran
open-parent-folder = Otwórz folder nadrzędny
open-original-folder = Otwórz oryginalny folder
open-link-target-location = Otwórz lokalizację docelową dowiązania
mixed = Mieszane
unsupported-server-scheme = Adresy „{ $scheme }://” nie są obsługiwane.
server-address-cannot-include-password = Adresy serwerów nie mogą zawierać hasła.
server-address-needs-host = Wpisz nazwę serwera lub adres IP.
invalid-server-address = Nieprawidłowy adres serwera: { $detail }
user-on-host = { $user } na { $host }
vfs-service-unavailable = Usługa zdalnego montowania jest niedostępna.
supported-server-addresses = Obsługiwane adresy: { $schemes }
dav-cleartext-notice = Nieszyfrowane WebDAV przesyła hasła i pliki otwartym tekstem. Wybierz davs://, jeśli jest dostępne.
forget-this-server = Zapomnij ten serwer
recent-servers = Ostatnie serwery
server-address = Adres serwera
connecting = Łączenie…
connect = Połącz
connect-to-server = Połącz z serwerem
connect-to-server-ellipsis = Połącz z serwerem…
authentication-required = Wymagane uwierzytelnianie
unknown-host-key-title = Nieznany klucz hosta
unknown-host-key-body = Nie można zweryfikować autentyczności hosta „{ $host }” (port { $port }). Sprawdź jego odcisk palca przed połączeniem.
changed-host-key-title = Klucz hosta uległ zmianie
changed-host-key-body = Klucz hosta dla „{ $host }” (port { $port }) nie pasuje do zapisanego klucza. Ktoś może przechwytywać połączenie lub klucz serwera został zastąpiony.
key-algorithm = Algorytm
sha256-fingerprint = Odcisk palca SHA-256
remember-host-key = Zapamiętaj klucz hosta
connect-anyway = Połącz mimo to
untrusted-certificate-title = Niezaufany certyfikat
untrusted-certificate-body = Nie można zaufać certyfikatowi dla „{ $host }” (port { $port }): { $reason }
certificate-subject = Podmiot
certificate-issuer = Wystawca
remember-certificate = Zapamiętaj certyfikat
unlock-device-title = Odblokuj „{ $name }”
unlock-device-default-body = Odblokuj urządzenie, przełącz połączenie USB w tryb przesyłania plików i spróbuj ponownie.
try-again = Spróbuj ponownie
connect-to-uri = Wpisz poświadczenia dla { $uri }.
connect-anonymously = Połącz anonimowo
username = Nazwa użytkownika
domain = Domena
password = Hasło
remember-password = Przechowywanie hasła
forget-immediately = Zapomnij natychmiast
remember-until-logout = Zapamiętaj do wylogowania
remember-forever = Zapamiętaj na zawsze
disconnect = Rozłącz
force-disconnect = Wymuś rozłączenie
forget-server = Zapomnij serwer
not-connected = Niepołączono
no-servers-found = Nie znaleziono serwerów
no-servers-found-description = Maszyny ogłaszające się w sieci pojawią się tutaj. Do innych można dotrzeć przez „Połącz z serwerem…”.
no-shared-folders = Brak udostępnionych folderów
connection-lost-reason = Utracono połączenie: { $reason }
cannot-run-remote-program = Programów ze zdalnych lokalizacji nie można uruchamiać.
about-summary = Przeglądaj i zarządzaj plikami
file-operations = Operacje na plikach
file-operations-running =
    { $count ->
        [one] Trwa { $count } operacja na plikach
        [few] Trwają { $count } operacje na plikach
        [many] Trwa { $count } operacji na plikach
       *[other] Trwa { $count } operacji na plikach
    }
file-operation-failed = Operacja na plikach nie powiodła się
all-file-operations-done = Wszystkie operacje na plikach zostały ukończone
show-details = Pokaż szczegóły
drive-unmounted = Dysk odmontowany
drive-unmounted-siblings-remain = Odmontowano; inne partycje tego dysku są nadal zamontowane
drive-is-in-use = „{ $name }” jest w użyciu
drive-busy-apps = Aplikacje nadal mają otwarte pliki na tym dysku:
drive-busy-generic = Zamknij pliki lub aplikacje korzystające z tego dysku i spróbuj ponownie.
force-eject = Wysuń mimo to
force-lock = Zablokuj mimo to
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
preview-truncated = Wyświetlanie pierwszych { $limit } tego pliku.
syncing-to-drive = Synchronizowanie z dyskiem…
drive-op-ejecting = Synchronizowanie i wysuwanie…
drive-op-locking = Synchronizowanie i blokowanie…
drive-op-waiting-transfers = Oczekiwanie na zakończenie transferów…
drive-writing-data = Zapisywanie danych na „{ $name }”. Nie odłączaj dysku.
drive-safe-to-remove = „{ $name }” można bezpiecznie usunąć
drive-transfers-heading = „{ $name }” ma aktywne transfery
drive-transfers-body = Zaczekaj na zakończenie tych transferów przed usunięciem dysku:
drive-transfers-paused-warning = Niektóre transfery są wstrzymane. Wznów je lub anuluj, aby dysk mógł zakończyć pracę.
keep-copying = Kontynuuj kopiowanie
cancel-transfers-and-eject = Anuluj transfery i wysuń
cancel-transfers-and-lock = Anuluj transfery i zablokuj
eject-when-finished = Wysuń po zakończeniu
lock-when-finished = Zablokuj po zakończeniu
drive-eject-queued = „{ $name }” zostanie wysunięty po zakończeniu transferów
drive-lock-queued = „{ $name }” zostanie zablokowany po zakończeniu transferów
drive-eject-queue-aborted = „{ $name }” nie został wysunięty, ponieważ transfer nie zakończył się
drive-lock-queue-aborted = „{ $name }” nie został zablokowany, ponieważ transfer nie zakończył się
applications = Aplikacje
appimage-management = Zarządzanie AppImage
appimage-management-description = Integruj pliki AppImage w folderze Aplikacje z programem uruchamiającym
install-to-applications = Zainstaluj w Aplikacjach
install-and-run = Zainstaluj i uruchom
run-once = Uruchom raz
open-appimage-title = Uruchomić „{ $name }”?
open-appimage-body = Zainstaluj „{ $name }” w { $folder }, aby dodać go do programu uruchamiającego, lub uruchom raz z obecnej lokalizacji.
uninstall-appimage-menu = Odinstaluj…
uninstall-appimage = Odinstaluj
uninstall-appimage-title = Odinstalować „{ $name }”?
uninstall-appimage-body = „{ $name }” zostanie przeniesiony do kosza, a jego wpis z programu uruchamiającego zostanie usunięty.
installed-appimage-name = Zainstalowano „{ $name }”
uninstalled-appimage-name = Odinstalowano „{ $name }”
appimage-settings-menu = Ustawienia…
appimage-settings-title = Ustawienia „{ $name }”
appimage-updates-section = Aktualizacje
appimage-update-url = Adres URL aktualizacji
appimage-asset-filter = Filtr zasobu
appimage-auto-update = Automatyczna aktualizacja
appimage-auto-update-description = Sprawdzaj codziennie w sieciach bez limitu i instaluj aktualizacje automatycznie
appimage-current-version = Wersja { $version }
appimage-version-unknown = Jeszcze nie sprawdzono
appimage-detected-update-source = Wykryto z osadzonych metadanych AppImage
appimage-checking-updates = Sprawdzanie aktualizacji…
appimage-up-to-date = Aktualna
appimage-up-to-date-version = Aktualna ({ $version })
appimage-update-available = Dostępna aktualizacja: { $version }
appimage-updating = Pobieranie i weryfikacja aktualizacji…
appimage-updated-to = Zaktualizowano do { $version }
appimage-check-for-updates = Sprawdź aktualizacje
appimage-update-now = Zaktualizuj teraz
appimage-launch-section = Uruchamianie
appimage-launch-args = Argumenty uruchamiania
appimage-env-vars = Zmienne środowiskowe
appimage-error-https-only = Adres URL aktualizacji musi zaczynać się od https://.
appimage-error-invalid-url = Wpisz prawidłowy adres HTTPS aktualizacji.
appimage-error-invalid-args = Argumenty uruchamiania zawierają niezamknięty cudzysłów lub nieprawidłowy znak.
appimage-error-invalid-env = Zmienne środowiskowe muszą mieć postać KLUCZ=wartość z prawidłowymi nazwami zmiennych.
appimage-update-error-redirects = Zbyt wiele przekierowań podczas sprawdzania aktualizacji.
appimage-update-error-network = Nie udało się połączyć z serwerem aktualizacji: { $detail }.
appimage-update-error-not-found = Nie znaleziono wydania pod tym adresem URL (HTTP 404).
appimage-update-error-http = Serwer aktualizacji zwrócił HTTP { $status }.
appimage-update-error-too-large = Odpowiedź aktualizacji przekroczyła maksymalny dozwolony rozmiar.
appimage-update-error-metadata = Nie udało się odczytać informacji o wydaniu z serwera aktualizacji.
appimage-update-error-no-asset = Nie znaleziono pasującego pliku AppImage w najnowszym wydaniu.
appimage-update-error-invalid-file = Pobrany plik nie jest prawidłowym AppImage typu 2.
appimage-update-error-wrong-arch = Pobrany AppImage nie pasuje do tej architektury procesora.
appimage-update-error-checksum = Weryfikacja sumy kontrolnej SHA-256 pobranej aktualizacji nie powiodła się.
appimage-update-error-io = Nie udało się zainstalować aktualizacji: { $detail }.
appimage-updated-notification-title = Zaktualizowano „{ $name }”
appimage-updated-notification-body = Zaktualizowano do { $version }. Poprzednia wersja została przeniesiona do kosza.
send-to-device = Wyślij na urządzenie
send-to-device-unavailable = Nie udało się wysłać na „{ $device }”: łączność jest niedostępna.
send-to-device-no-local-files = Na urządzenie można wysyłać tylko lokalne pliki i foldery.
send-to-device-failed = Nie udało się wysłać na „{ $device }”: { $detail }
file-chooser = Wybór plików
