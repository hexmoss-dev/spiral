# The Russian of Spiral's strings.

grid-view = В виде сетки
list-view = В виде списка
column-view = В виде столбцов
name = Имя
size = Размер
type = Тип
modified = Изменён
trashed = В корзине
custom = Свой цвет
red = Красный
orange = Оранжевый
yellow = Жёлтый
green = Зелёный
blue = Синий
purple = Фиолетовый
grey = Серый
none = Нет
folder-names-cannot-contain = Имена папок не могут содержать «/».
file-names-cannot-contain = Имена файлов не могут содержать «/».
a-folder-cannot-be-called-name = Папку нельзя назвать «{ $name }».
a-file-cannot-be-called-name = Файл нельзя назвать «{ $name }».
folder-name-is-too-long = Имя папки слишком длинное.
file-name-is-too-long = Имя файла слишком длинное.
folders-with-at-the-beginning-of = Папки, имя которых начинается с «.», скрыты.
files-with-at-the-beginning-of = Файлы, имя которых начинается с «.», скрыты.
copy = копия
computer = Компьютер
system = Система
size-volume = Том { $size }
volume = Том
device-is-not-mounted = Устройство не смонтировано.
home = Домашняя папка
file-system = Файловая система
trash = Корзина
recent = Недавние
favorites = Избранное
folder = Папка
broken-link = Битая ссылка
accessed = Последний доступ
created = Создан
owner = Владелец
group = Группа
permissions = Права
date-modified = Дата изменения
mime-type = Тип MIME
image = Изображение
video = Видео
audio = Аудио
plain-text = Простой текст
markdown-document = Документ Markdown
html-document = Документ HTML
rust-source = Исходный код Rust
python-script = Сценарий Python
pdf-document = Документ PDF
zip-archive = Архив ZIP
tar-archive = Архив Tar
gzip-tar-archive = Архив Tar, сжатый Gzip
xz-tar-archive = Архив Tar, сжатый XZ
zstandard-tar-archive = Архив Tar, сжатый Zstandard
n-7-zip-archive = Архив 7-Zip
appimage = AppImage
program = Программа
desktop-entry = Ярлык рабочего стола
json-document = Документ JSON
toml-document = Документ TOML
binary-file = Двоичный файл
count-item =
    { $count ->
        [one] { $count } объект
        [few] { $count } объекта
        [many] { $count } объектов
       *[other] { $count } объектов
    }
yesterday = Вчера
no-application-is-installed-to-open = Не установлено приложение, которое открывает этот файл.
renaming-count-file =
    { $count ->
        [one] Переименовывается { $count } файл
        [few] Переименовываются { $count } файла
        [many] Переименовываются { $count } файлов
       *[other] Переименовываются { $count } файлов
    }
creating-folder-name = Создание папки «{ $name }»
creating-name = Создание «{ $name }»
saving-pasted-image = Сохранение вставленного изображения
compressing-to-name = Сжатие в «{ $name }»
changing-permissions-in-folder = Изменение прав в «{ $folder }»
renamed-to-name = Переименовано в «{ $name }»
renamed-count-file =
    { $count ->
        [one] Переименован { $count } файл
        [few] Переименовано { $count } файла
        [many] Переименовано { $count } файлов
       *[other] Переименовано { $count } файлов
    }
created-folder-name = Создана папка «{ $name }»
created-name = Создано: «{ $name }»
changed-permissions-in-folder = Права в «{ $folder }» изменены
moved-count-file =
    { $count ->
        [one] Перемещён { $count } файл
        [few] Перемещено { $count } файла
        [many] Перемещено { $count } файлов
       *[other] Перемещено { $count } файлов
    }
saved-pasted-image = Вставленное изображение сохранено
opens-on-any-system-without-extra = Открывается в любой системе без дополнительных программ
small-archives-slower-to-create = Небольшие архивы, создаются медленнее
fast-to-create-and-to-extract = Быстро создаются и распаковываются
small-archives-may-need-an-extra = Небольшие архивы, для открытия может понадобиться отдельная программа
widely-supported-larger-archives = Широкая поддержка, больший размер
bubblewrap-is-not-installed-so-archive = bubblewrap не установлен, поэтому инструменты для архивов нельзя запустить безопасно
extracting-name = Распаковка «{ $name }»
creating-zip-archives-needs-zip-or = Для создания архивов zip нужен zip или 7-Zip
n-7-zip-is-required-to-create-7z = Для создания архивов 7z нужен 7-Zip
tar-is-required-to-create-tar = Для создания архивов tar нужен tar
compressing = Сжатие…
cancelled = Отменено
paused = На паузе
failed = Не удалось
done-of-total = { $done } из { $total }
done-of-total-file =
    { $total ->
        [one] { $done } из { $total } файла
        [few] { $done } из { $total } файлов
        [many] { $done } из { $total } файлов
       *[other] { $done } из { $total } файлов
    }
preparing-count-file =
    { $count ->
        [one] Подготовка… { $count } файл
        [few] Подготовка… { $count } файла
        [many] Подготовка… { $count } файлов
       *[other] Подготовка… { $count } файлов
    }
waiting-for-your-answer = Ожидание вашего ответа
the-permissions-of-count-item-could =
    { $count ->
        [one] Не удалось изменить права { $count } объекта.
        [few] Не удалось изменить права { $count } объектов.
        [many] Не удалось изменить права { $count } объектов.
       *[other] Не удалось изменить права { $count } объектов.
    }
only-files-folders-and-links-can = Копировать можно только файлы, папки и ссылки
link-to-name = Ссылка на { $name }
pasted-image = Вставленное изображение
enter-a-valid-file-name = Введите правильное имя файла.
location-does-not-exist = Расположение не существует.
choose = Выбрать
open = Открыть
save = Сохранить
search-folder = Поиск в папке…
enter-location = Введите расположение…
edit-location = Изменить адрес
back = Назад
forward = Вперёд
parent-folder = Родительская папка
search = Поиск
sort = Сортировка
show-hidden-files = Показывать скрытые файлы
larger-icons = Крупнее значки
smaller-icons = Мельче значки
a-z = А–Я
z-a = Я–А
last-modified = По дате изменения
first-modified = Сначала старые
places = Места
bookmarks = Закладки
folder-is-empty = Папка пуста
file-name = Имя файла
filter = Фильтр
cancel = Отмена
clear = Очистить
pause = Пауза
resume = Продолжить
new-folder = Новая папка
a-folder-with-this-name-already = Папка с таким именем уже существует.
folder-name = Имя папки
create = Создать
title = Название
author = Автор
pages = Страницы
page-size = Размер страницы
words = Слова
slides = Слайды
artist = Исполнитель
album = Альбом
album-artist = Исполнитель альбома
track = Дорожка
year = Год
genre = Жанр
dimensions = Размеры
duration = Длительность
taken = Снято
camera = Камера
lens = Объектив
exposure = Экспозиция
audio-tracks = Звуковые дорожки
subtitles = Субтитры
value-mm = { $value } мм
value-s = { $value } с
value-fps = { $value } кадр/с
mono = Моно
stereo = Стерео
count-channel =
    { $count ->
        [one] { $count } канал
        [few] { $count } канала
        [many] { $count } каналов
       *[other] { $count } каналов
    }
value-khz = { $value } кГц
value-kbit-s = { $value } кбит/с
value-bit = { $value } бит
restore = Восстановить
empty-trash = Очистить корзину
items-in-trash-can-be-restored = Объекты в корзине можно восстановить или удалить безвозвратно.
could-not-open-folder = Не удалось открыть папку
no-results-found = Ничего не найдено
try-a-different-search-term-or = Попробуйте другой поисковый запрос или измените фильтры.
trash-is-empty = Корзина пуста
no-favorites = Нет избранного
star-files-and-folders-to-find = Отмечайте файлы и папки звёздочкой, чтобы находить их здесь.
no-recent-files = Нет недавних файлов
no-tagged-files = Нет файлов с тегами
anything = Любой
folders = Папки
documents = Документы
images = Изображения
videos = Видео
pdf = PDF
spreadsheets = Электронные таблицы
any-time = Любое время
today = Сегодня
past-week = За последнюю неделю
past-month = За последний месяц
past-year = За последний год
both = Оба
content = Содержимое
location = Расположение
original-location = Исходное расположение
trashed-on = Дата удаления
collapse = Свернуть
expand = Развернуть
favorite = Избранное
this-computer = Этот компьютер
removable-drives = Съёмные диски
network = Сеть
hide-hidden-drives = Скрыть скрытые диски
show-count-hidden-drive =
    { $count ->
        [one] Показать { $count } скрытый диск
        [few] Показать { $count } скрытых диска
        [many] Показать { $count } скрытых дисков
       *[other] Показать { $count } скрытых дисков
    }
no-drives-found = Диски не найдены
free-free-of-total = { $free } свободно из { $total }
free-room = свободно { $free }
locked-click-to-unlock = Заблокировано — нажмите, чтобы разблокировать
not-mounted-click-to-mount = Не смонтировано — нажмите, чтобы смонтировать
eject = Извлечь
desktop = Рабочий стол
root = Корень
devices = Устройства
tags = Теги
nothing-was-trashed-or-deleted = Ничего не перемещено в корзину и не удалено
retry = Повторить
skip = Пропустить
this-location-does-not-support-trashing = Это расположение не поддерживает корзину. Удалить его безвозвратно, а вместе с ним и любой другой объект, который тоже нельзя переместить в корзину?
this-location-does-not-support-trashing-delete = Это расположение не поддерживает корзину. Удалить безвозвратно?
cannot-move-name-to-trash = Не удалось переместить «{ $name }» в корзину
delete-permanently = Удалить безвозвратно
you-cannot-move-a-folder-into = Нельзя переместить папку саму в себя.
you-cannot-copy-a-folder-into = Нельзя скопировать папку саму в себя.
the-destination-folder-is-inside-the = Папка назначения находится внутри исходной папки.
ok = ОК
enter-password = Введите пароль
name-is-password-protected = «{ $name }» защищён паролем
program-takes-the-password-on-its = { $program } получает пароль в командной строке, где его могут прочитать другие программы, пока он работает. Если установлен 7-Zip, пароль передаётся скрыто.
extract = Распаковать
merging-will-ask-for-confirmation-before = При объединении будет запрошено подтверждение перед заменой каждого файла в папке, конфликтующего с копируемыми файлами.
another-file-with-the-same-name = Файл с таким именем уже существует в «{ $folder }». При замене его содержимое будет перезаписано.
original-folder = Исходная папка
merge-with = Объединить с
original-file = Исходный файл
replace-with = Заменить на
select-a-new-name-for-the = Выбрать новое имя для назначения
reset = Сбросить
apply-this-action-to-all-files = Применить это действие ко всем файлам и папкам
rename = Переименовать
merge = Объединить
replace = Заменить
size-size = Размер: { $size }
last-modified-date = Последнее изменение: { $date }
show-file-operations = Показать файловые операции
undo = Отменить
show = Показать
a-file-with-this-name-already = Файл с таким именем уже существует.
new-file = Новый файл
an-item-with-this-name-already = Объект с таким именем уже существует.
find-replace = Найти и заменить
add-text = Добавить текст
numbering = Нумерация
find = Найти
text = Текст
append-before-extension = Добавить перед расширением
prefix = Префикс
start-at = Начать с
digits = Цифр
preview = Просмотр
batch-rename = Пакетное переименование
archive = Архив
archive-name = Имя архива
format = Формат
compress = Сжать
copy-to-folder = Копировать в папку
copy-here = Копировать сюда
move-to-folder = Переместить в папку
move-here = Переместить сюда
link-here = Создать ссылку здесь
extract-to-folder = Распаковать в папку
extract-here = Распаковать сюда
up = Вверх
name-will-be-permanently-deleted-and = «{ $name }» будет удалён безвозвратно, его нельзя будет восстановить.
count-item-will-be-permanently-deleted =
    { $count ->
        [one] { $count } объект будет удалён безвозвратно, его нельзя будет восстановить.
        [few] { $count } объекта будут удалены безвозвратно, их нельзя будет восстановить.
        [many] { $count } объектов будут удалены безвозвратно, их нельзя будет восстановить.
       *[other] { $count } объектов будут удалены безвозвратно, их нельзя будет восстановить.
    }
delete-permanently-2 = Удалить безвозвратно?
delete = Удалить
empty-trash-2 = Очистить корзину?
all-items-in-the-trash-will = Все объекты в корзине будут безвозвратно удалены.
run-program = Запустить программу?
name-is-not-marked-as-executable = «{ $name }» не помечен как исполняемый. Сделать его исполняемым и запустить?
it-runs-command = Он запускает: { $command }
run = Запустить
default = По умолчанию
no-applications-found = Приложения не найдены
filter-applications = Фильтр приложений…
show-all-applications = Показать все приложения
always-use-for-this-file-type = Всегда использовать для этого типа файлов
open-with = Открыть с помощью
enter-the-passphrase-to-unlock-name = Введите парольную фразу, чтобы разблокировать «{ $name }».
passphrase = Парольная фраза
unlock-drive = Разблокировать диск
unlock = Разблокировать
lock = Заблокировать
star = Избранное
visible-columns = Видимые столбцы
first = Первая
second = Вторая
third = Третья
captions-are-shown-under-file-names = Подписи показываются под именами файлов в виде сетки.
captions = Подписи
pattern = Шаблон
select-items-matching = Выделить по шаблону
select = Выбрать
local-files-only = Только локальные файлы
always = Всегда
never = Никогда
display = Отображение
sort-folders-before-files = Папки перед файлами
expandable-folders-in-list-view = Раскрывающиеся папки в виде списка
remember-view-per-folder = Запоминать вид для каждой папки
open-media-folders-in-grid-view = Открывать папки с медиа в виде сетки
formatting = Формат
file-sizes = Размеры файлов
decimal-1000 = Десятичные (1000)
binary-1024 = Двоичные (1024)
dates = Даты
relative = Относительный
full = Полные
sidebar = Боковая панель
show-file-system = Показывать файловую систему
show-favorites = Показывать избранное
show-computer-page = Показывать страницу «Компьютер»
computer-system-summary = Сведения о системе компьютера
start-new-windows-at = Новые окна открываются в
colour-tags = Цветные теги
interaction = Взаимодействие
open-items-with = Открывать объекты
double-click = Двойным щелчком
single-click = Одинарным щелчком
ask-on-drag-and-drop = Спрашивать при перетаскивании
performance = Производительность
thumbnails = Миниатюры
maximum-thumbnail-size-mb = Наибольший размер для миниатюр (МБ)
count-items-in-folders = Подсчитывать объекты в папках
search-in-subfolders = Поиск во вложенных папках
context-menu = Контекстное меню
create-link = Создать ссылку
open-in-new-tab = Открыть в новой вкладке
open-in-new-window = Открыть в новом окне
copy-to = Копировать в…
move-to = Переместить в…
application-actions = Действия приложений
application-actions-description = Действия, которые другие приложения добавляют в контекстное меню файлов.
layout = Расположение
arrangement = Расстановка
align-to-grid = Выравнивать по сетке
free = Свободно
sorted = Упорядочено
alignment = Выравнивание
right = Справа
left = Слева
icon-size = Размер значков
icon-spacing = Промежуток между значками
show-captions = Показывать подписи
items = Объекты
home-folder = Домашняя папка
mounted-drives = Подключённые диски
show-on-every-display = Показывать на каждом дисплее
preferences = Параметры
views = Просмотр
behaviour = Поведение
general = Общие
calculating = Вычисление…
list-files-only = Только просмотр списка
access-files = Доступ к файлам
create-and-delete-files = Создание и удаление файлов
read-only = Только чтение
read-and-write = Чтение и запись
others = Остальные
executable = Исполняемый
allow-running-as-a-program = Разрешить выполнение как программы
you-are-not-the-owner-so = Вы не владелец, поэтому не можете изменить эти права.
change-permissions-for-enclosed-files = Изменить права вложенных файлов…
properties = Свойства
unchanged = Без изменений
change-permissions-for-enclosed-files-2 = Изменить права вложенных файлов
change = Изменить
for-name-and-everything-in-it = Для «{ $name }» и всего, что в ней.
files = Файлы
previous-page = Предыдущая страница
next-page = Следующая страница
zoom-out = Уменьшить
zoom-in = Увеличить
fit = Вписать
fit-to-window = Вписать в окно
open-in-terminal = Открыть в терминале
open-item-location = Открыть расположение объекта
open-item-location-in-new-tab = Открыть расположение объекта в новой вкладке
open-with-2 = Открыть с помощью…
run-as-a-program = Запустить как программу
cut = Вырезать
copy-2 = Копировать
copy-to-other-pane = Копировать в другую панель
move-to-other-pane = Переместить в другую панель
paste-into-folder = Вставить в папку
extract-to = Распаковать в…
new-folder-with-selection = Новая папка с выделенным…
compress-2 = Сжать…
add-to-favorites = Добавить в избранное
remove-from-favorites = Убрать из избранного
restore-from-trash = Восстановить из корзины
rename-2 = Переименовать…
move-to-trash = Удалить в корзину
delete-permanently-3 = Удалить безвозвратно…
delete-from-trash = Удалить из корзины…
unmount = Отмонтировать
new-folder-2 = Новая папка…
new-document = Новый документ…
new-document-2 = Новый документ
paste = Вставить
paste-as-link = Вставить как ссылку
select-all = Выделить всё
add-to-bookmarks = Добавить в закладки
empty-document = Пустой документ
remove-bookmark = Удалить закладку
show-in-sidebar = Показывать на боковой панели
hide-from-sidebar = Скрыть с боковой панели
show-hidden-places = Показать скрытые места
copy-location = Копировать расположение
move-tab-left = Переместить вкладку влево
move-tab-right = Переместить вкладку вправо
move-tab-to-new-window = Переместить вкладку в новое окно
close-other-tabs = Закрыть другие вкладки
close-tab = Закрыть вкладку
show-all-tabs = Показать все вкладки
all-tabs = Все вкладки
close-window = Закрыть окно
next-tab = Следующая вкладка
previous-tab = Предыдущая вкладка
invert-selection = Инвертировать выделение
mount = Смонтировать
show-on-computer-page = Показывать на странице «Компьютер»
hide-from-computer-page = Скрыть со страницы «Компьютер»
count-selected =
    { $count ->
        [one] Выделен { $count }
        [few] Выделено { $count }
        [many] Выделено { $count }
       *[other] Выделено { $count }
    }
selection-mode = Режим выделения
done = Готово
search-files = Искать файлы…
card-view = В виде карточек
operations-percent = Операции ({ $percent }%)
view = Вид
file = Файл
edit = Правка
go = Переход
window = Окно
details = Подробности
split-view = Двухпанельный режим
switch-pane = Переключить панель
grid = Сетка
list = Список
columns = Столбцы
normal-size = Обычный размер
visible-columns-2 = Видимые столбцы…
captions-2 = Подписи…
new-tab = Новая вкладка
navigation = Навигация
reload = Обновить
windows-tabs = Окна и вкладки
new-window = Новое окно
reopen-closed-tab = Восстановить закрытую вкладку
quick-preview = Быстрый просмотр
redo = Повторить
could-not-change-the-permissions = Не удалось изменить права
drive-ejected = Диск извлечён
drive-locked = «{ $name }» заблокирован
untitled-document = Безымянный документ
count-item-selected =
    { $count ->
        [one] Выбран { $count } объект
        [few] Выбрано { $count } объекта
        [many] Выбрано { $count } объектов
       *[other] Выбрано { $count } объектов
    }
link-target = Цель ссылки
moving-name-to-folder = Перемещение «{ $name }» в «{ $folder }»
moving-count-file-to-folder =
    { $count ->
        [one] Перемещается { $count } файл в «{ $folder }»
        [few] Перемещаются { $count } файла в «{ $folder }»
        [many] Перемещаются { $count } файлов в «{ $folder }»
       *[other] Перемещаются { $count } файлов в «{ $folder }»
    }
copying-name-to-folder = Копирование «{ $name }» в «{ $folder }»
copying-count-file-to-folder =
    { $count ->
        [one] Копируется { $count } файл в «{ $folder }»
        [few] Копируются { $count } файла в «{ $folder }»
        [many] Копируются { $count } файлов в «{ $folder }»
       *[other] Копируются { $count } файлов в «{ $folder }»
    }
moving-name-to-trash = Перемещение «{ $name }» в корзину
moving-count-file-to-trash =
    { $count ->
        [one] Перемещается { $count } файл в корзину
        [few] Перемещаются { $count } файла в корзину
        [many] Перемещаются { $count } файлов в корзину
       *[other] Перемещаются { $count } файлов в корзину
    }
deleting-name = Удаление «{ $name }»
deleting-count-file =
    { $count ->
        [one] Удаляется { $count } файл
        [few] Удаляются { $count } файла
        [many] Удаляются { $count } файлов
       *[other] Удаляются { $count } файлов
    }
restoring-name = Восстановление «{ $name }»
restoring-count-file =
    { $count ->
        [one] Восстанавливается { $count } файл
        [few] Восстанавливаются { $count } файла
        [many] Восстанавливаются { $count } файлов
       *[other] Восстанавливаются { $count } файлов
    }
extracting-count-archive =
    { $count ->
        [one] Распаковывается { $count } архив
        [few] Распаковываются { $count } архива
        [many] Распаковываются { $count } архивов
       *[other] Распаковываются { $count } архивов
    }
creating-link-to-name = Создание ссылки на «{ $name }»
creating-count-link =
    { $count ->
        [one] Создаётся { $count } ссылка
        [few] Создаются { $count } ссылки
        [many] Создаётся { $count } ссылок
       *[other] Создаётся { $count } ссылок
    }
moved-name = Перемещено: «{ $name }»
copied-name = Скопировано: «{ $name }»
copied-count-file =
    { $count ->
        [one] Скопирован { $count } файл
        [few] Скопировано { $count } файла
        [many] Скопировано { $count } файлов
       *[other] Скопировано { $count } файлов
    }
moved-name-to-trash = В корзину перемещено: «{ $name }»
moved-count-file-to-trash =
    { $count ->
        [one] В корзину перемещён { $count } файл
        [few] В корзину перемещено { $count } файла
        [many] В корзину перемещено { $count } файлов
       *[other] В корзину перемещено { $count } файлов
    }
deleted-name = Удалено: «{ $name }»
deleted-count-file =
    { $count ->
        [one] Удалён { $count } файл
        [few] Удалено { $count } файла
        [many] Удалено { $count } файлов
       *[other] Удалено { $count } файлов
    }
restored-name = Восстановлено: «{ $name }»
restored-count-file =
    { $count ->
        [one] Восстановлен { $count } файл
        [few] Восстановлено { $count } файла
        [many] Восстановлено { $count } файлов
       *[other] Восстановлено { $count } файлов
    }
extracted-name = Распаковано: «{ $name }»
extracted-count-archive =
    { $count ->
        [one] Распакован { $count } архив
        [few] Распаковано { $count } архива
        [many] Распаковано { $count } архивов
       *[other] Распаковано { $count } архивов
    }
created-link-to-name = Создана ссылка на «{ $name }»
created-count-link =
    { $count ->
        [one] Создана { $count } ссылка
        [few] Создано { $count } ссылки
        [many] Создано { $count } ссылок
       *[other] Создано { $count } ссылок
    }
renaming-name-to-new-name = Переименование «{ $name }» в «{ $new_name }»
count-second =
    { $count ->
        [one] { $count } секунда
        [few] { $count } секунды
        [many] { $count } секунд
       *[other] { $count } секунд
    }
count-minute =
    { $count ->
        [one] { $count } минута
        [few] { $count } минуты
        [many] { $count } минут
       *[other] { $count } минут
    }
count-hour =
    { $count ->
        [one] { $count } час
        [few] { $count } часа
        [many] { $count } часов
       *[other] { $count } часов
    }
cannot-extract-name-install-programs = Не удалось распаковать «{ $name }»: установите { $programs }
done-time-left-rate-s = { $done }, осталось { $time } ({ $rate }/с)
number-of-total = { $number } из { $total }
error-while-trashing-name = Ошибка при удалении в корзину «{ $name }»
error-while-moving-name = Ошибка при перемещении «{ $name }»
error-while-copying-name = Ошибка при копировании «{ $name }»
error-while-deleting-name = Ошибка при удалении «{ $name }»
error-while-renaming-name = Ошибка при переименовании «{ $name }»
merge-folder-name = Объединить папку «{ $name }»?
replace-file-name = Заменить файл «{ $name }»?
a-file-named-name-exists-in-folder = Файл с таким именем уже есть в «{ $folder }». Замена перезапишет его содержимое.
replace-count-files =
    { $count ->
        [one] Заменить { $count } файл?
        [few] Заменить { $count } файла?
        [many] Заменить { $count } файлов?
       *[other] Заменить { $count } файлов?
    }
files-with-these-names-exist-in-folder = Файлы с такими именами уже есть в «{ $folder }». Замена перезапишет их содержимое.
cut-count-item =
    { $count ->
        [one] Вырезан { $count } объект
        [few] Вырезано { $count } объекта
        [many] Вырезано { $count } объектов
       *[other] Вырезано { $count } объектов
    }
copied-count-item =
    { $count ->
        [one] Скопирован { $count } объект
        [few] Скопировано { $count } объекта
        [many] Скопировано { $count } объектов
       *[other] Скопировано { $count } объектов
    }
new-tag = Новый тег
new-tag-2 = Новый тег…
add = Добавить
custom-2 = Свой цвет…
tag-colour = Цвет тега
remove = Удалить
remove-2 = Удалить…
remove-tag-name = Удалить тег «{ $name }»?
no-file-carries-it = Его нет ни на одном файле.
it-will-be-taken-off-the =
    { $count ->
        [one] Он будет снят с { $count } файла, на котором стоит.
        [few] Он будет снят с { $count } файлов, на которых стоит.
        [many] Он будет снят с { $count } файлов, на которых стоит.
       *[other] Он будет снят с { $count } файлов, на которых стоит.
    }
could-not-tag-name = Не удалось добавить тег к «{ $name }»
change-icon = Сменить значок…
reset-icon = Сбросить значок
select-custom-icon = Выбрать значок
could-not-change-icon = Не удалось сменить значок
could-not-paste-image = Не удалось вставить изображение
disk = Диск
usage = Использование
used = Занято
capacity = Ёмкость
label = Метка
mounted-at = Точка монтирования
device = Устройство
subvolume = Подтом
compression = Сжатие
access = Доступ
encryption = Шифрование
drive = Накопитель
model = Модель
partition-table = Таблица разделов
partition = Раздел
open-in-disks = Открыть в «Дисках»
nvme = NVMe
optical-drive = Оптический привод
sd-card = SD-карта
usb-flash-drive = Флеш-накопитель USB
usb-drive = Накопитель USB
hdd = HDD
ssd = SSD
arrange-icons = Расставить значки
in-a-grid = По сетке
by-sort-order = По порядку сортировки
anywhere = Где угодно
sort-by = Сортировать
reversed-order = Обратный порядок
sort-now = Упорядочить сейчас
desktop-settings = Параметры рабочего стола…
terminal = Терминал
automatic = Автоматически
sort-order = Порядок сортировки
main-display = Основной экран
open-parent-folder = Открыть родительскую папку
open-original-folder = Открыть исходную папку
open-link-target-location = Открыть расположение цели ссылки
mixed = Смешанные
unsupported-server-scheme = Адреса «{ $scheme }://» не поддерживаются.
server-address-cannot-include-password = Адрес сервера не может содержать пароль.
server-address-needs-host = Введите имя сервера или IP-адрес.
invalid-server-address = Недопустимый адрес сервера: { $detail }
user-on-host = { $user } на { $host }
vfs-service-unavailable = Служба удалённого монтирования недоступна.
supported-server-addresses = Поддерживаемые адреса: { $schemes }
dav-cleartext-notice = Обычный WebDAV передаёт пароли и файлы без шифрования. По возможности используйте davs://.
forget-this-server = Забыть этот сервер
recent-servers = Недавние серверы
server-address = Адрес сервера
connecting = Подключение…
connect = Подключиться
connect-to-server = Подключиться к серверу
connect-to-server-ellipsis = Подключиться к серверу…
authentication-required = Требуется аутентификация
unknown-host-key-title = Неизвестный ключ узла
unknown-host-key-body = Подлинность узла «{ $host }» (порт { $port }) не удалось проверить. Проверьте его отпечаток перед подключением.
changed-host-key-title = Ключ узла изменился
changed-host-key-body = Ключ узла «{ $host }» (порт { $port }) не совпадает с сохранённым. Кто-то может перехватывать соединение, или ключ сервера был заменён.
key-algorithm = Алгоритм
sha256-fingerprint = Отпечаток SHA-256
remember-host-key = Запомнить ключ узла
connect-anyway = Подключиться всё равно
untrusted-certificate-title = Недоверенный сертификат
untrusted-certificate-body = Сертификату для «{ $host }» (порт { $port }) не удалось доверять: { $reason }
certificate-subject = Субъект
certificate-issuer = Издатель
remember-certificate = Запомнить сертификат
unlock-device-title = Разблокируйте «{ $name }»
unlock-device-default-body = Разблокируйте устройство и переключите его USB-подключение в режим передачи файлов, затем попробуйте снова.
try-again = Попробовать снова
connect-to-uri = Введите учётные данные для { $uri }.
connect-anonymously = Подключиться анонимно
username = Имя пользователя
domain = Домен
password = Пароль
remember-password = Хранение пароля
forget-immediately = Забыть сразу
remember-until-logout = Запомнить до выхода из сеанса
remember-forever = Запомнить навсегда
disconnect = Отключить
force-disconnect = Отключить принудительно
forget-server = Забыть сервер
not-connected = Не подключено
no-servers-found = Серверы не найдены
no-servers-found-description = Здесь отображаются устройства, объявляющие себя в сети. К остальным можно подключиться через «Подключиться к серверу…».
no-shared-folders = Нет общих папок
connection-lost-reason = Соединение потеряно: { $reason }
cannot-run-remote-program = Программы в удалённых расположениях нельзя запускать.
about-summary = Просмотр и управление файлами
file-operations = Операции с файлами
file-operations-running =
    { $count ->
        [one] Выполняется { $count } операция с файлами
        [few] Выполняются { $count } операции с файлами
        [many] Выполняется { $count } операций с файлами
       *[other] Выполняется { $count } операций с файлами
    }
file-operation-failed = Ошибка операции с файлами
all-file-operations-done = Все операции с файлами завершены
show-details = Показать подробности
drive-unmounted = Диск размонтирован
drive-unmounted-siblings-remain = Размонтировано; другие разделы на этом диске ещё смонтированы
drive-is-in-use = «{ $name }» используется
drive-busy-apps = Приложения всё ещё используют файлы на этом диске:
drive-busy-generic = Закройте файлы или приложения, использующие этот диск, и повторите попытку.
force-eject = Извлечь всё равно
force-lock = Заблокировать всё равно
unit-bytes = Б
unit-kb = кБ
unit-mb = МБ
unit-gb = ГБ
unit-tb = ТБ
unit-pb = ПБ
unit-kib = КиБ
unit-mib = МиБ
unit-gib = ГиБ
unit-tib = ТиБ
unit-pib = ПиБ
preview-truncated = Показаны первые { $limit } этого файла.
syncing-to-drive = Синхронизация с диском…
drive-op-ejecting = Синхронизация и извлечение…
drive-op-locking = Синхронизация и блокировка…
drive-op-waiting-transfers = Ожидание завершения передач…
drive-writing-data = Запись данных на «{ $name }». Не отключайте диск.
drive-safe-to-remove = «{ $name }» можно безопасно извлечь
drive-transfers-heading = На «{ $name }» выполняются передачи
drive-transfers-body = Дождитесь завершения этих передач перед извлечением диска:
drive-transfers-paused-warning = Некоторые передачи приостановлены. Возобновите или отмените их для завершения.
keep-copying = Продолжить
cancel-transfers-and-eject = Отменить передачи и извлечь
cancel-transfers-and-lock = Отменить передачи и заблокировать
eject-when-finished = Извлечь по завершении
lock-when-finished = Заблокировать по завершении
drive-eject-queued = «{ $name }» будет извлечён после завершения передач
drive-lock-queued = «{ $name }» будет заблокирован после завершения передач
drive-eject-queue-aborted = «{ $name }» не был извлечён, так как передача не завершилась
drive-lock-queue-aborted = «{ $name }» не был заблокирован, так как передача не завершилась
applications = Приложения
appimage-management = Управление AppImage
appimage-management-description = Интегрировать AppImage в папке «Приложения» в меню приложений
install-to-applications = Установить в «Приложения»
install-and-run = Установить и запустить
run-once = Запустить один раз
open-appimage-title = Запустить «{ $name }»?
open-appimage-body = Установите «{ $name }» в папку «{ $folder }», чтобы добавить приложение в меню запуска, или запустите его один раз из текущего расположения.
uninstall-appimage-menu = Удалить…
uninstall-appimage = Удалить
uninstall-appimage-title = Удалить «{ $name }»?
uninstall-appimage-body = «{ $name }» будет перемещено в корзину, а его запись запуска будет удалена.
installed-appimage-name = Установлено «{ $name }»
uninstalled-appimage-name = Удалено «{ $name }»
appimage-settings-menu = Параметры…
appimage-settings-title = Параметры «{ $name }»
appimage-updates-section = Обновления
appimage-update-url = Адрес обновлений
appimage-asset-filter = Фильтр файла
appimage-auto-update = Автообновление
appimage-auto-update-description = Проверять ежедневно в безлимитных сетях и устанавливать обновления автоматически
appimage-current-version = Версия { $version }
appimage-version-unknown = Ещё не проверялось
appimage-detected-update-source = Обнаружено во встроенных метаданных AppImage
appimage-checking-updates = Проверка обновлений…
appimage-up-to-date = Установлена последняя версия
appimage-up-to-date-version = Установлена последняя версия ({ $version })
appimage-update-available = Доступно обновление: { $version }
appimage-updating = Загрузка и проверка обновления…
appimage-updated-to = Обновлено до { $version }
appimage-check-for-updates = Проверить обновления
appimage-update-now = Обновить сейчас
appimage-launch-section = Запуск
appimage-launch-args = Аргументы запуска
appimage-env-vars = Переменные окружения
appimage-error-https-only = Адрес обновлений должен начинаться с https://.
appimage-error-invalid-url = Введите корректный адрес обновлений HTTPS.
appimage-error-invalid-args = Аргументы запуска содержат незакрытую кавычку или недопустимый символ.
appimage-error-invalid-env = Переменные окружения должны иметь вид KEY=value с допустимыми именами.
appimage-update-error-redirects = Слишком много перенаправлений при проверке обновлений.
appimage-update-error-network = Не удалось связаться с сервером обновлений: { $detail }.
appimage-update-error-not-found = По этому адресу обновлений релиз не найден (HTTP 404).
appimage-update-error-http = Сервер обновлений вернул HTTP { $status }.
appimage-update-error-too-large = Ответ сервера обновлений превысил допустимый размер.
appimage-update-error-metadata = Не удалось прочитать сведения о релизе с сервера обновлений.
appimage-update-error-no-asset = В последнем релизе не найден подходящий файл AppImage.
appimage-update-error-invalid-file = Загруженный файл не является корректным AppImage типа 2.
appimage-update-error-wrong-arch = Загруженный AppImage не соответствует архитектуре этого процессора.
appimage-update-error-checksum = Проверка контрольной суммы SHA-256 загруженного обновления не пройдена.
appimage-update-error-io = Не удалось установить обновление: { $detail }.
appimage-updated-notification-title = Обновлено «{ $name }»
appimage-updated-notification-body = Обновлено до версии { $version }. Предыдущая версия перемещена в корзину.
send-to-device = Отправить на устройство
send-to-device-unavailable = Не удалось отправить на «{ $device }»: Подключение недоступно.
send-to-device-no-local-files = На устройство можно отправлять только локальные файлы и папки.
send-to-device-failed = Не удалось отправить на «{ $device }»: { $detail }
file-chooser = Выбор файлов
