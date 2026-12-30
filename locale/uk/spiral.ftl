# The Ukrainian of Spiral's strings.

grid-view = У вигляді сітки
list-view = У вигляді списку
column-view = У вигляді стовпчиків
name = Назва
size = Розмір
type = Тип
modified = Змінено
trashed = У смітнику
custom = Власний колір
red = Червоний
orange = Помаранчевий
yellow = Жовтий
green = Зелений
blue = Синій
purple = Фіолетовий
grey = Сірий
none = Немає
folder-names-cannot-contain = Назви тек не можуть містити «/».
file-names-cannot-contain = Назви файлів не можуть містити «/».
a-folder-cannot-be-called-name = Теку не можна назвати «{ $name }».
a-file-cannot-be-called-name = Файл не можна назвати «{ $name }».
folder-name-is-too-long = Назва теки задовга.
file-name-is-too-long = Назва файлу задовга.
folders-with-at-the-beginning-of = Теки, назва яких починається з «.», приховані.
files-with-at-the-beginning-of = Файли, назва яких починається з «.», приховані.
copy = копія
computer = Комп’ютер
system = Система
size-volume = Том { $size }
volume = Том
device-is-not-mounted = Пристрій не змонтовано.
home = Домівка
file-system = Файлова система
trash = Смітник
recent = Нещодавні
favorites = Улюблене
folder = Тека
broken-link = Пошкоджене посилання
accessed = Останній доступ
created = Створено
owner = Власник
group = Група
permissions = Права доступу
date-modified = Дата зміни
mime-type = Тип MIME
image = Зображення
video = Відео
audio = Звук
plain-text = Звичайний текст
markdown-document = Документ Markdown
html-document = Документ HTML
rust-source = Код Rust
python-script = Сценарій Python
pdf-document = Документ PDF
zip-archive = Архів ZIP
tar-archive = Архів Tar
gzip-tar-archive = Архів Tar, стиснений Gzip
xz-tar-archive = Архів Tar, стиснений XZ
zstandard-tar-archive = Архів Tar, стиснений Zstandard
n-7-zip-archive = Архів 7-Zip
appimage = AppImage
program = Програма
desktop-entry = Запис стільниці
json-document = Документ JSON
toml-document = Документ TOML
binary-file = Двійковий файл
count-item =
    { $count ->
        [one] { $count } об’єкт
        [few] { $count } об’єкти
        [many] { $count } об’єктів
       *[other] { $count } об’єктів
    }
yesterday = Учора
no-application-is-installed-to-open = Немає встановленої програми, яка відкриває цей файл.
renaming-count-file =
    { $count ->
        [one] Перейменовується { $count } файл
        [few] Перейменовуються { $count } файли
        [many] Перейменовуються { $count } файлів
       *[other] Перейменовуються { $count } файлів
    }
creating-folder-name = Створення теки «{ $name }»
creating-name = Створення «{ $name }»
saving-pasted-image = Збереження вставленого зображення
compressing-to-name = Стиснення до «{ $name }»
changing-permissions-in-folder = Зміна прав доступу в «{ $folder }»
renamed-to-name = Перейменовано на «{ $name }»
renamed-count-file =
    { $count ->
        [one] Перейменовано { $count } файл
        [few] Перейменовано { $count } файли
        [many] Перейменовано { $count } файлів
       *[other] Перейменовано { $count } файлів
    }
created-folder-name = Створено теку «{ $name }»
created-name = Створено: «{ $name }»
changed-permissions-in-folder = Права доступу в «{ $folder }» змінено
moved-count-file =
    { $count ->
        [one] Переміщено { $count } файл
        [few] Переміщено { $count } файли
        [many] Переміщено { $count } файлів
       *[other] Переміщено { $count } файлів
    }
saved-pasted-image = Вставлене зображення збережено
opens-on-any-system-without-extra = Відкривається в будь-якій системі без додаткових програм
small-archives-slower-to-create = Невеликі архіви, створюються повільніше
fast-to-create-and-to-extract = Швидко створюються й розпаковуються
small-archives-may-need-an-extra = Невеликі архіви, для відкриття може знадобитися окрема програма
widely-supported-larger-archives = Широка підтримка, більший розмір
bubblewrap-is-not-installed-so-archive = bubblewrap не встановлено, тож інструменти для архівів не можна запустити безпечно
extracting-name = Розпакування «{ $name }»
creating-zip-archives-needs-zip-or = Для створення архівів zip потрібен zip або 7-Zip
n-7-zip-is-required-to-create-7z = Для створення архівів 7z потрібен 7-Zip
tar-is-required-to-create-tar = Для створення архівів tar потрібен tar
compressing = Стиснення…
cancelled = Скасовано
paused = Призупинено
failed = Не вдалося
done-of-total = { $done } з { $total }
done-of-total-file =
    { $total ->
        [one] { $done } з { $total } файла
        [few] { $done } з { $total } файлів
        [many] { $done } з { $total } файлів
       *[other] { $done } з { $total } файлів
    }
preparing-count-file =
    { $count ->
        [one] Підготовка… { $count } файл
        [few] Підготовка… { $count } файли
        [many] Підготовка… { $count } файлів
       *[other] Підготовка… { $count } файлів
    }
waiting-for-your-answer = Очікування вашої відповіді
the-permissions-of-count-item-could =
    { $count ->
        [one] Не вдалося змінити права доступу { $count } об’єкта.
        [few] Не вдалося змінити права доступу { $count } об’єктів.
        [many] Не вдалося змінити права доступу { $count } об’єктів.
       *[other] Не вдалося змінити права доступу { $count } об’єктів.
    }
only-files-folders-and-links-can = Копіювати можна лише файли, теки й посилання
link-to-name = Посилання на { $name }
pasted-image = Вставлене зображення
enter-a-valid-file-name = Введіть правильну назву файла.
location-does-not-exist = Розташування не існує.
choose = Вибрати
open = Відкрити
save = Зберегти
search-folder = Пошук у теці…
enter-location = Введіть розташування…
edit-location = Змінити адресу
back = Назад
forward = Вперед
parent-folder = Батьківська тека
search = Пошук
sort = Упорядкування
show-hidden-files = Показувати приховані файли
larger-icons = Більші значки
smaller-icons = Менші значки
a-z = А–Я
z-a = Я–А
last-modified = За датою зміни
first-modified = Спочатку старі
places = Місця
bookmarks = Закладки
folder-is-empty = Тека порожня
file-name = Назва файла
filter = Фільтр
cancel = Скасувати
clear = Очистити
pause = Пауза
resume = Продовжити
new-folder = Нова тека
a-folder-with-this-name-already = Тека з такою назвою вже існує.
folder-name = Назва теки
create = Створити
title = Назва
author = Автор
pages = Сторінки
page-size = Розмір сторінки
words = Слова
slides = Слайди
artist = Виконавець
album = Альбом
album-artist = Виконавець альбому
track = Доріжка
year = Рік
genre = Жанр
dimensions = Розміри
duration = Тривалість
taken = Знято
camera = Камера
lens = Об'єктив
exposure = Експозиція
audio-tracks = Звукові доріжки
subtitles = Субтитри
value-mm = { $value } мм
value-s = { $value } с
value-fps = { $value } кадр/с
mono = Моно
stereo = Стерео
count-channel =
    { $count ->
        [one] { $count } канал
        [few] { $count } канали
        [many] { $count } каналів
       *[other] { $count } каналів
    }
value-khz = { $value } кГц
value-kbit-s = { $value } кбіт/с
value-bit = { $value } біт
restore = Відновити
empty-trash = Спорожнити смітник
items-in-trash-can-be-restored = Об’єкти у смітнику можна відновити або вилучити остаточно.
could-not-open-folder = Не вдалося відкрити теку
no-results-found = Нічого не знайдено
try-a-different-search-term-or = Спробуйте інший пошуковий запит або змініть фільтри.
trash-is-empty = Смітник порожній
no-favorites = Немає улюбленого
star-files-and-folders-to-find = Позначайте файли й теки зірочкою, щоб знаходити їх тут.
no-recent-files = Немає нещодавніх файлів
no-tagged-files = Немає файлів з тегами
anything = Будь-який
folders = Теки
documents = Документи
images = Зображення
videos = Відео
pdf = PDF
spreadsheets = Електронні таблиці
any-time = Будь-коли
today = Сьогодні
past-week = За останній тиждень
past-month = За останній місяць
past-year = За останній рік
both = Обидва
content = Вміст
location = Розташування
original-location = Початкове розташування
trashed-on = Дата вилучення
collapse = Згорнути
expand = Розгорнути
favorite = Улюблене
this-computer = Цей комп’ютер
removable-drives = Знімні диски
network = Мережа
hide-hidden-drives = Сховати приховані диски
show-count-hidden-drive =
    { $count ->
        [one] Показати { $count } прихований диск
        [few] Показати { $count } приховані диски
        [many] Показати { $count } прихованих дисків
       *[other] Показати { $count } прихованих дисків
    }
no-drives-found = Дисків не знайдено
free-free-of-total = { $free } вільно з { $total }
free-room = вільно { $free }
locked-click-to-unlock = Заблоковано — натисніть, щоб розблокувати
not-mounted-click-to-mount = Не змонтовано — натисніть, щоб змонтувати
eject = Витягнути
desktop = Стільниця
root = Корінь
devices = Пристрої
tags = Теги
nothing-was-trashed-or-deleted = Нічого не переміщено у смітник і не вилучено
retry = Повторити
skip = Пропустити
this-location-does-not-support-trashing = Це розташування не підтримує смітник. Вилучити його остаточно, а разом із ним і будь-який інший об’єкт, який теж не можна перемістити у смітник?
this-location-does-not-support-trashing-delete = Це розташування не підтримує смітник. Вилучити остаточно?
cannot-move-name-to-trash = Не вдалося перемістити «{ $name }» у смітник
delete-permanently = Вилучити остаточно
you-cannot-move-a-folder-into = Не можна перемістити теку саму в себе.
you-cannot-copy-a-folder-into = Не можна скопіювати теку саму в себе.
the-destination-folder-is-inside-the = Тека призначення міститься всередині початкової теки.
ok = Гаразд
enter-password = Введіть пароль
name-is-password-protected = «{ $name }» захищено паролем
program-takes-the-password-on-its = { $program } отримує пароль у командному рядку, де його можуть прочитати інші програми, поки він працює. Якщо встановлено 7-Zip, пароль передається приховано.
extract = Розпакувати
merging-will-ask-for-confirmation-before = Під час об’єднання буде запитано підтвердження перед заміною кожного файла в теці, що конфліктує з файлами, які копіюються.
another-file-with-the-same-name = Файл з такою назвою вже існує в «{ $folder }». Під час заміни його вміст буде перезаписано.
original-folder = Початкова тека
merge-with = Об’єднати з
original-file = Початковий файл
replace-with = Замінити на
select-a-new-name-for-the = Вибрати нову назву для призначення
reset = Скинути
apply-this-action-to-all-files = Застосувати цю дію до всіх файлів і тек
rename = Перейменувати
merge = Об’єднати
replace = Замінити
size-size = Розмір: { $size }
last-modified-date = Остання зміна: { $date }
show-file-operations = Показати файлові операції
undo = Повернути
show = Показати
a-file-with-this-name-already = Файл з такою назвою вже існує.
new-file = Новий файл
an-item-with-this-name-already = Об’єкт з такою назвою вже існує.
find-replace = Знайти і замінити
add-text = Додати текст
numbering = Нумерація
find = Знайти
text = Текст
append-before-extension = Додати перед розширенням
prefix = Префікс
start-at = Почати з
digits = Цифр
preview = Перегляд
batch-rename = Перейменування кількох
archive = Архів
archive-name = Назва архіву
format = Формат
compress = Стиснути
copy-to-folder = Копіювати в теку
copy-here = Копіювати сюди
move-to-folder = Пересунути в теку
move-here = Пересунути сюди
link-here = Створити посилання тут
extract-to-folder = Розпакувати в теку
extract-here = Розпакувати сюди
up = Вгору
name-will-be-permanently-deleted-and = «{ $name }» буде вилучено остаточно, його неможливо буде відновити.
count-item-will-be-permanently-deleted =
    { $count ->
        [one] { $count } об’єкт буде вилучено остаточно, його неможливо буде відновити.
        [few] { $count } об’єкти буде вилучено остаточно, їх неможливо буде відновити.
        [many] { $count } об’єктів буде вилучено остаточно, їх неможливо буде відновити.
       *[other] { $count } об’єктів буде вилучено остаточно, їх неможливо буде відновити.
    }
delete-permanently-2 = Вилучити остаточно?
delete = Вилучити
empty-trash-2 = Спорожнити смітник?
all-items-in-the-trash-will = Усі об’єкти у смітнику буде остаточно вилучено.
run-program = Запустити програму?
name-is-not-marked-as-executable = «{ $name }» не позначено як виконуваний. Зробити його виконуваним і запустити?
it-runs-command = Він запускає: { $command }
run = Запустити
default = Типово
no-applications-found = Застосунків не знайдено
filter-applications = Фільтрувати програми…
show-all-applications = Показати всі застосунки
always-use-for-this-file-type = Завжди використовувати для цього типу файлів
open-with = Відкрити за допомогою
enter-the-passphrase-to-unlock-name = Введіть парольну фразу, щоб розблокувати «{ $name }».
passphrase = Парольна фраза
unlock-drive = Розблокувати диск
unlock = Розблокувати
lock = Заблокувати
star = Улюблене
visible-columns = Видимі стовпчики
first = Перший
second = Другий
third = Третій
captions-are-shown-under-file-names = Підписи показуються під назвами файлів у вигляді сітки.
captions = Підписи
pattern = Взірець
select-items-matching = Вибрати за взірцем
select = Вибрати
local-files-only = Лише локальні файли
always = Завжди
never = Ніколи
display = Показ
sort-folders-before-files = Теки перед файлами
expandable-folders-in-list-view = Розгортувані теки у вигляді списку
remember-view-per-folder = Запам’ятовувати вигляд для кожної теки
open-media-folders-in-grid-view = Відкривати теки з медіа у вигляді сітки
formatting = Формат
file-sizes = Розміри файлів
decimal-1000 = Десяткові (1000)
binary-1024 = Двійкові (1024)
dates = Дати
relative = Відносний
full = Повні
sidebar = Бічна панель
show-file-system = Показувати файлову систему
show-favorites = Показувати улюблене
show-computer-page = Показувати сторінку «Комп’ютер»
computer-system-summary = Відомості про систему комп’ютера
start-new-windows-at = Нові вікна відкриваються в
colour-tags = Кольорові теги
interaction = Взаємодія
open-items-with = Відкривати об’єкти
double-click = Подвійним клацанням
single-click = Одинарним клацанням
ask-on-drag-and-drop = Питати при перетягуванні
performance = Швидкодія
thumbnails = Мініатюри
maximum-thumbnail-size-mb = Найбільший розмір для мініатюр (МБ)
count-items-in-folders = Підраховувати об’єкти в теках
search-in-subfolders = Пошук у підтеках
context-menu = Контекстне меню
create-link = Створити посилання
open-in-new-tab = Відкрити в новій вкладці
open-in-new-window = Відкрити в новому вікні
copy-to = Копіювати до…
move-to = Пересунути до…
application-actions = Дії програм
application-actions-description = Дії, які інші програми додають до контекстного меню файлів.
layout = Розташування
arrangement = Розстановка
align-to-grid = Вирівнювати за сіткою
free = Вільно
sorted = Упорядковано
alignment = Вирівнювання
right = Праворуч
left = Ліворуч
icon-size = Розмір піктограм
icon-spacing = Проміжок між значками
show-captions = Показувати підписи
items = Об’єкти
home-folder = Домашня тека
mounted-drives = Змонтовані диски
show-on-every-display = Показувати на кожному дисплеї
preferences = Параметри
views = Перегляд
behaviour = Поведінка
general = Загальне
calculating = Обчислення…
list-files-only = Лише перегляд списку
access-files = Доступ до файлів
create-and-delete-files = Створення та вилучення файлів
read-only = Лише читання
read-and-write = Читання та запис
others = Інші
executable = Виконуваний
allow-running-as-a-program = Дозволити запуск як програми
you-are-not-the-owner-so = Ви не власник, тому не можете змінити ці права доступу.
change-permissions-for-enclosed-files = Змінити права доступу вкладених файлів…
properties = Властивості
unchanged = Без змін
change-permissions-for-enclosed-files-2 = Змінити права доступу вкладених файлів
change = Змінити
for-name-and-everything-in-it = Для «{ $name }» і всього, що в ній.
files = Файли
previous-page = Попередня сторінка
next-page = Наступна сторінка
zoom-out = Зменшити
zoom-in = Збільшити
fit = Вмістити
fit-to-window = Вмістити у вікно
open-in-terminal = Відкрити в терміналі
open-item-location = Відкрити розташування об’єкта
open-item-location-in-new-tab = Відкрити розташування об’єкта в новій вкладці
open-with-2 = Відкрити за допомогою…
run-as-a-program = Запустити як програму
cut = Вирізати
copy-2 = Копіювати
copy-to-other-pane = Копіювати до іншої панелі
move-to-other-pane = Пересунути до іншої панелі
paste-into-folder = Вставити в теку
extract-to = Розпакувати до…
new-folder-with-selection = Нова тека з вибраним…
compress-2 = Стиснути…
add-to-favorites = Додати до улюбленого
remove-from-favorites = Вилучити з улюбленого
restore-from-trash = Відновити зі смітника
rename-2 = Перейменувати…
move-to-trash = Пересунути у смітник
delete-permanently-3 = Вилучити остаточно…
delete-from-trash = Вилучити зі смітника…
unmount = Демонтувати
new-folder-2 = Нова тека…
new-document = Новий документ…
new-document-2 = Новий документ
paste = Вставити
paste-as-link = Вставити як посилання
select-all = Вибрати все
add-to-bookmarks = Додати до закладок
empty-document = Порожній документ
remove-bookmark = Вилучити закладку
show-in-sidebar = Показувати на бічній панелі
hide-from-sidebar = Сховати з бічної панелі
show-hidden-places = Показати приховані місця
copy-location = Копіювати розташування
move-tab-left = Пересунути вкладку ліворуч
move-tab-right = Пересунути вкладку праворуч
move-tab-to-new-window = Пересунути вкладку в нове вікно
close-other-tabs = Закрити інші вкладки
close-tab = Закрити вкладку
show-all-tabs = Показати всі вкладки
all-tabs = Усі вкладки
close-window = Закрити вікно
next-tab = Наступна вкладка
previous-tab = Попередня вкладка
invert-selection = Інвертувати виділення
mount = Змонтувати
show-on-computer-page = Показувати на сторінці «Комп’ютер»
hide-from-computer-page = Сховати зі сторінки «Комп’ютер»
count-selected =
    { $count ->
        [one] Вибрано { $count }
        [few] Вибрано { $count }
        [many] Вибрано { $count }
       *[other] Вибрано { $count }
    }
selection-mode = Режим вибору
done = Готово
search-files = Шукати файли…
card-view = У вигляді карток
operations-percent = Операції ({ $percent }%)
view = Перегляд
file = Файл
edit = Редагування
go = Перехід
window = Вікно
details = Подробиці
split-view = Двопанельний режим
switch-pane = Перемкнути панель
grid = Сітка
list = Список
columns = Стовпчики
normal-size = Звичайний розмір
visible-columns-2 = Видимі стовпчики…
captions-2 = Підписи…
new-tab = Нова вкладка
navigation = Навігація
reload = Оновити
windows-tabs = Вікна і вкладки
new-window = Нове вікно
reopen-closed-tab = Відновити закриту вкладку
quick-preview = Швидкий перегляд
redo = Повторити
could-not-change-the-permissions = Не вдалося змінити права доступу
drive-ejected = Диск витягнуто
drive-locked = «{ $name }» заблоковано
untitled-document = Документ без назви
count-item-selected =
    { $count ->
        [one] Вибрано { $count } об’єкт
        [few] Вибрано { $count } об’єкти
        [many] Вибрано { $count } об’єктів
       *[other] Вибрано { $count } об’єктів
    }
link-target = Ціль посилання
moving-name-to-folder = Переміщення «{ $name }» до «{ $folder }»
moving-count-file-to-folder =
    { $count ->
        [one] Переміщується { $count } файл до «{ $folder }»
        [few] Переміщуються { $count } файли до «{ $folder }»
        [many] Переміщуються { $count } файлів до «{ $folder }»
       *[other] Переміщуються { $count } файлів до «{ $folder }»
    }
copying-name-to-folder = Копіювання «{ $name }» до «{ $folder }»
copying-count-file-to-folder =
    { $count ->
        [one] Копіюється { $count } файл до «{ $folder }»
        [few] Копіюються { $count } файли до «{ $folder }»
        [many] Копіюються { $count } файлів до «{ $folder }»
       *[other] Копіюються { $count } файлів до «{ $folder }»
    }
moving-name-to-trash = Переміщення «{ $name }» у смітник
moving-count-file-to-trash =
    { $count ->
        [one] Переміщується { $count } файл у смітник
        [few] Переміщуються { $count } файли у смітник
        [many] Переміщуються { $count } файлів у смітник
       *[other] Переміщуються { $count } файлів у смітник
    }
deleting-name = Вилучення «{ $name }»
deleting-count-file =
    { $count ->
        [one] Вилучається { $count } файл
        [few] Вилучаються { $count } файли
        [many] Вилучаються { $count } файлів
       *[other] Вилучаються { $count } файлів
    }
restoring-name = Відновлення «{ $name }»
restoring-count-file =
    { $count ->
        [one] Відновлюється { $count } файл
        [few] Відновлюються { $count } файли
        [many] Відновлюються { $count } файлів
       *[other] Відновлюються { $count } файлів
    }
extracting-count-archive =
    { $count ->
        [one] Розпаковується { $count } архів
        [few] Розпаковуються { $count } архіви
        [many] Розпаковуються { $count } архівів
       *[other] Розпаковуються { $count } архівів
    }
creating-link-to-name = Створення посилання на «{ $name }»
creating-count-link =
    { $count ->
        [one] Створюється { $count } посилання
        [few] Створюються { $count } посилання
        [many] Створюється { $count } посилань
       *[other] Створюється { $count } посилань
    }
moved-name = Переміщено: «{ $name }»
copied-name = Скопійовано: «{ $name }»
copied-count-file =
    { $count ->
        [one] Скопійовано { $count } файл
        [few] Скопійовано { $count } файли
        [many] Скопійовано { $count } файлів
       *[other] Скопійовано { $count } файлів
    }
moved-name-to-trash = У смітник переміщено: «{ $name }»
moved-count-file-to-trash =
    { $count ->
        [one] У смітник переміщено { $count } файл
        [few] У смітник переміщено { $count } файли
        [many] У смітник переміщено { $count } файлів
       *[other] У смітник переміщено { $count } файлів
    }
deleted-name = Вилучено: «{ $name }»
deleted-count-file =
    { $count ->
        [one] Вилучено { $count } файл
        [few] Вилучено { $count } файли
        [many] Вилучено { $count } файлів
       *[other] Вилучено { $count } файлів
    }
restored-name = Відновлено: «{ $name }»
restored-count-file =
    { $count ->
        [one] Відновлено { $count } файл
        [few] Відновлено { $count } файли
        [many] Відновлено { $count } файлів
       *[other] Відновлено { $count } файлів
    }
extracted-name = Розпаковано: «{ $name }»
extracted-count-archive =
    { $count ->
        [one] Розпаковано { $count } архів
        [few] Розпаковано { $count } архіви
        [many] Розпаковано { $count } архівів
       *[other] Розпаковано { $count } архівів
    }
created-link-to-name = Створено посилання на «{ $name }»
created-count-link =
    { $count ->
        [one] Створено { $count } посилання
        [few] Створено { $count } посилання
        [many] Створено { $count } посилань
       *[other] Створено { $count } посилань
    }
renaming-name-to-new-name = Перейменування «{ $name }» на «{ $new_name }»
count-second =
    { $count ->
        [one] { $count } секунда
        [few] { $count } секунди
        [many] { $count } секунд
       *[other] { $count } секунд
    }
count-minute =
    { $count ->
        [one] { $count } хвилина
        [few] { $count } хвилини
        [many] { $count } хвилин
       *[other] { $count } хвилин
    }
count-hour =
    { $count ->
        [one] { $count } година
        [few] { $count } години
        [many] { $count } годин
       *[other] { $count } годин
    }
cannot-extract-name-install-programs = Не вдалося розпакувати «{ $name }»: встановіть { $programs }
done-time-left-rate-s = { $done }, залишилось { $time } ({ $rate }/с)
number-of-total = { $number } з { $total }
error-while-trashing-name = Помилка під час вилучення у смітник «{ $name }»
error-while-moving-name = Помилка під час переміщення «{ $name }»
error-while-copying-name = Помилка під час копіювання «{ $name }»
error-while-deleting-name = Помилка під час вилучення «{ $name }»
error-while-renaming-name = Помилка під час перейменування «{ $name }»
merge-folder-name = Об’єднати теку «{ $name }»?
replace-file-name = Замінити файл «{ $name }»?
a-file-named-name-exists-in-folder = Файл з такою назвою вже є в «{ $folder }». Заміна перезапише його вміст.
replace-count-files =
    { $count ->
        [one] Замінити { $count } файл?
        [few] Замінити { $count } файли?
        [many] Замінити { $count } файлів?
       *[other] Замінити { $count } файлів?
    }
files-with-these-names-exist-in-folder = Файли з такими назвами вже є в «{ $folder }». Заміна перезапише їхній вміст.
cut-count-item =
    { $count ->
        [one] Вирізано { $count } об’єкт
        [few] Вирізано { $count } об’єкти
        [many] Вирізано { $count } об’єктів
       *[other] Вирізано { $count } об’єктів
    }
copied-count-item =
    { $count ->
        [one] Скопійовано { $count } об’єкт
        [few] Скопійовано { $count } об’єкти
        [many] Скопійовано { $count } об’єктів
       *[other] Скопійовано { $count } об’єктів
    }
new-tag = Новий тег
new-tag-2 = Новий тег…
add = Додати
custom-2 = Власний колір…
tag-colour = Колір тегу
remove = Вилучити
remove-2 = Вилучити…
remove-tag-name = Вилучити тег «{ $name }»?
no-file-carries-it = Його немає на жодному файлі.
it-will-be-taken-off-the =
    { $count ->
        [one] Його буде знято з { $count } файла, на якому він стоїть.
        [few] Його буде знято з { $count } файлів, на яких він стоїть.
        [many] Його буде знято з { $count } файлів, на яких він стоїть.
       *[other] Його буде знято з { $count } файлів, на яких він стоїть.
    }
could-not-tag-name = Не вдалося додати тег до «{ $name }»
change-icon = Змінити піктограму…
reset-icon = Скинути піктограму
select-custom-icon = Вибрати піктограму
could-not-change-icon = Не вдалося змінити піктограму
could-not-paste-image = Не вдалося вставити зображення
disk = Диск
usage = Використання
used = Зайнято
capacity = Місткість
label = Мітка
mounted-at = Точка монтування
device = Пристрій
subvolume = Підтом
compression = Стиснення
access = Доступ
encryption = Шифрування
drive = Накопичувач
model = Модель
partition-table = Таблиця розділів
partition = Розділ
open-in-disks = Відкрити в «Дисках»
nvme = NVMe
optical-drive = Оптичний привід
sd-card = SD-картка
usb-flash-drive = Флеш-накопичувач USB
usb-drive = Накопичувач USB
hdd = HDD
ssd = SSD
arrange-icons = Розставити піктограми
in-a-grid = За сіткою
by-sort-order = За порядком упорядкування
anywhere = Будь-де
sort-by = Упорядкувати
reversed-order = Зворотний порядок
sort-now = Впорядкувати зараз
desktop-settings = Параметри стільниці…
terminal = Термінал
automatic = Автоматично
sort-order = Порядок сортування
main-display = Основний екран
open-parent-folder = Відкрити батьківську теку
open-original-folder = Відкрити початкову теку
open-link-target-location = Відкрити розташування цілі посилання
mixed = Різні
unsupported-server-scheme = Адреси «{ $scheme }://» не підтримуються.
server-address-cannot-include-password = Адреса сервера не може містити пароль.
server-address-needs-host = Введіть назву сервера або IP-адресу.
invalid-server-address = Некоректна адреса сервера: { $detail }
user-on-host = { $user } на { $host }
vfs-service-unavailable = Служба віддаленого монтування недоступна.
supported-server-addresses = Підтримувані адреси: { $schemes }
dav-cleartext-notice = Звичайний WebDAV передає паролі й файли без шифрування. За можливості використовуйте davs://.
forget-this-server = Забути цей сервер
recent-servers = Нещодавні сервери
server-address = Адреса сервера
connecting = Під’єднання…
connect = Під’єднатися
connect-to-server = Під’єднатися до сервера
connect-to-server-ellipsis = Під’єднатися до сервера…
authentication-required = Потрібна автентифікація
unknown-host-key-title = Невідомий ключ вузла
unknown-host-key-body = Справжність вузла «{ $host }» (порт { $port }) не вдалося перевірити. Перевірте його відбиток перед під’єднанням.
changed-host-key-title = Ключ вузла змінився
changed-host-key-body = Ключ вузла «{ $host }» (порт { $port }) не збігається зі збереженим. Хтось може перехоплювати з’єднання, або ключ сервера було замінено.
key-algorithm = Алгоритм
sha256-fingerprint = Відбиток SHA-256
remember-host-key = Запам’ятати ключ вузла
connect-anyway = Під’єднатися попри це
untrusted-certificate-title = Недовірений сертифікат
untrusted-certificate-body = Сертифікату для «{ $host }» (порт { $port }) не вдалося довіряти: { $reason }
certificate-subject = Суб’єкт
certificate-issuer = Видавець
remember-certificate = Запам’ятати сертифікат
unlock-device-title = Розблокуйте «{ $name }»
unlock-device-default-body = Розблокуйте пристрій і перемкніть його USB-з’єднання в режим передавання файлів, а потім спробуйте знову.
try-again = Спробувати знову
connect-to-uri = Введіть облікові дані для { $uri }.
connect-anonymously = Під’єднатися анонімно
username = Ім’я користувача
domain = Домен
password = Пароль
remember-password = Зберігання пароля
forget-immediately = Забути одразу
remember-until-logout = Запам’ятати до виходу із сеансу
remember-forever = Запам’ятати назавжди
disconnect = Від’єднати
force-disconnect = Примусово від’єднати
forget-server = Забути сервер
not-connected = Не під’єднано
no-servers-found = Серверів не знайдено
no-servers-found-description = Тут показуються пристрої, що оголошують себе в мережі. До інших можна під’єднатися через «Під’єднатися до сервера…».
no-shared-folders = Немає спільних тек
connection-lost-reason = З’єднання втрачено: { $reason }
cannot-run-remote-program = Програми у віддалених розташуваннях не можна запускати.
about-summary = Перегляд і керування файлами
file-operations = Операції з файлами
file-operations-running =
    { $count ->
        [one] Виконується { $count } операція з файлами
        [few] Виконуються { $count } операції з файлами
        [many] Виконується { $count } операцій з файлами
       *[other] Виконується { $count } операцій з файлами
    }
file-operation-failed = Помилка операції з файлами
all-file-operations-done = Усі операції з файлами завершено
show-details = Показати подробиці
drive-unmounted = Диск відмонтовано
drive-unmounted-siblings-remain = Відмонтовано; інші розділи на цьому диску ще змонтовано
drive-is-in-use = «{ $name }» використовується
drive-busy-apps = Програми все ще використовують файли на цьому диску:
drive-busy-generic = Закрийте файли або програми, які використовують цей диск, і повторіть спробу.
force-eject = Витягнути все одно
force-lock = Заблокувати все одно
unit-bytes = Б
unit-kb = кБ
unit-mb = МБ
unit-gb = ГБ
unit-tb = ТБ
unit-pb = ПБ
unit-kib = КіБ
unit-mib = МіБ
unit-gib = ГіБ
unit-tib = ТіБ
unit-pib = ПіБ
preview-truncated = Показано перші { $limit } цього файлу.
syncing-to-drive = Синхронізація з диском…
drive-op-ejecting = Синхронізація та витягання…
drive-op-locking = Синхронізація та блокування…
drive-op-waiting-transfers = Очікування завершення передач…
drive-writing-data = Запис даних на «{ $name }». Не від’єднуйте диск.
drive-safe-to-remove = «{ $name }» можна безпечно витягти
drive-transfers-heading = На «{ $name }» тривають передачі
drive-transfers-body = Дочекайтеся завершення цих передач перед витяганням диска:
drive-transfers-paused-warning = Деякі передачі призупинено. Відновіть або скасуйте їх для завершення.
keep-copying = Продовжити
cancel-transfers-and-eject = Скасувати передачі та витягти
cancel-transfers-and-lock = Скасувати передачі та заблокувати
eject-when-finished = Витягти після завершення
lock-when-finished = Заблокувати після завершення
drive-eject-queued = «{ $name }» буде витягнуто після завершення передач
drive-lock-queued = «{ $name }» буде заблоковано після завершення передач
drive-eject-queue-aborted = «{ $name }» не витягнуто, оскільки передача не завершилася
drive-lock-queue-aborted = «{ $name }» не заблоковано, оскільки передача не завершилася
applications = Програми
appimage-management = Керування AppImage
appimage-management-description = Інтегрувати AppImage у теці «Програми» в меню програм
install-to-applications = Встановити до «Програм»
install-and-run = Встановити й запустити
run-once = Запустити один раз
open-appimage-title = Запустити «{ $name }»?
open-appimage-body = Встановіть «{ $name }» до теки «{ $folder }», щоб додати програму до меню запуску, або запустіть її один раз із поточного місця.
uninstall-appimage-menu = Видалити…
uninstall-appimage = Видалити
uninstall-appimage-title = Видалити «{ $name }»?
uninstall-appimage-body = «{ $name }» буде переміщено до смітника, а його запис запуску буде вилучено.
installed-appimage-name = Встановлено «{ $name }»
uninstalled-appimage-name = Видалено «{ $name }»
appimage-settings-menu = Параметри…
appimage-settings-title = Параметри «{ $name }»
appimage-updates-section = Оновлення
appimage-update-url = Адреса оновлень
appimage-asset-filter = Фільтр файлу
appimage-auto-update = Автооновлення
appimage-auto-update-description = Перевіряти щодня в безлімітних мережах і встановлювати оновлення автоматично
appimage-current-version = Версія { $version }
appimage-version-unknown = Ще не перевірялося
appimage-detected-update-source = Виявлено у вбудованих метаданих AppImage
appimage-checking-updates = Перевірка оновлень…
appimage-up-to-date = Встановлено останню версію
appimage-up-to-date-version = Встановлено останню версію ({ $version })
appimage-update-available = Доступне оновлення: { $version }
appimage-updating = Завантаження та перевірка оновлення…
appimage-updated-to = Оновлено до { $version }
appimage-check-for-updates = Перевірити оновлення
appimage-update-now = Оновити зараз
appimage-launch-section = Запуск
appimage-launch-args = Аргументи запуску
appimage-env-vars = Змінні середовища
appimage-error-https-only = Адреса оновлень повинна починатися з https://.
appimage-error-invalid-url = Введіть коректну адресу оновлень HTTPS.
appimage-error-invalid-args = Аргументи запуску містять незакриті лапки або неприпустимий символ.
appimage-error-invalid-env = Змінні середовища мають бути у форматі KEY=value з коректними іменами.
appimage-update-error-redirects = Забагато перенаправлень під час перевірки оновлень.
appimage-update-error-network = Не вдалося зв’язатися із сервером оновлень: { $detail }.
appimage-update-error-not-found = За цією адресою оновлень реліз не знайдено (HTTP 404).
appimage-update-error-http = Сервер оновлень повернув HTTP { $status }.
appimage-update-error-too-large = Відповідь сервера оновлень перевищила допустимий розмір.
appimage-update-error-metadata = Не вдалося прочитати відомості про реліз із сервера оновлень.
appimage-update-error-no-asset = В останньому релізі не знайдено відповідний файл AppImage.
appimage-update-error-invalid-file = Завантажений файл не є коректним AppImage типу 2.
appimage-update-error-wrong-arch = Завантажений AppImage не відповідає архітектурі цього процесора.
appimage-update-error-checksum = Перевірка контрольної суми SHA-256 завантаженого оновлення не вдалася.
appimage-update-error-io = Не вдалося встановити оновлення: { $detail }.
appimage-updated-notification-title = Оновлено «{ $name }»
appimage-updated-notification-body = Оновлено до версії { $version }. Попередню версію переміщено до смітника.
send-to-device = Надіслати на пристрій
send-to-device-unavailable = Не вдалося надіслати на «{ $device }»: З'єднання недоступне.
send-to-device-no-local-files = На пристрій можна надсилати лише локальні файли й теки.
send-to-device-failed = Не вдалося надіслати на «{ $device }»: { $detail }
file-chooser = Вибір файлів
