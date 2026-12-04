# archline

Переносимая сборка Arch Linux + Hyprland: репозиторий разворачивается
в полноценную систему на любой машине через `install.sh` с live-ISO.
Никаких жёстко зашитых имён пользователей, домашних путей,
geo-координат или названий дисплеев — всё спрашивается при установке
или определяется автоматически.

- `collect.sh` — собирает конфиги из `$HOME` в `dotfiles/home.tar.gz`,
  поверх кладёт `overlay/home`. Систему не меняет. Машинно-зависимые
  файлы (закладки GTK, state-файлы, старые конфиги) выкидываются
  через список `LEGACY`. Бандл закоммичен в репу — это и есть
  «моя система из коробки» для тех, кто ставит как есть.
- `overlay/home` — файлы, написанные руками: `hyprland.lua`
  (Lua-конфиг, Hyprland >= 0.55), `hypridle.conf`, `hyprlock.conf`
  (фон `starry-sky.png` из стартовых обоев), Waybar `config.jsonc`/`style.css`,
  `power-menu.sh`, `power-profile.sh`, `happ-autostart.sh` +
  `autostart/Happ.desktop`, `toggle-hotkeys-help.sh` + `hotkeys.txt`/`hotkeys.lesskey`,
  `wallpapers/girl-2.png` (дефолт; `~/.config/hypr/wallpaper` хранит
  выбранный путь и в бандл не входит), стартовые обои в
  `overlay/home/Pictures/wallpapers` (~10 шт, пикер ищет их там),
  `wallpaper-picker.py`
  (GTK4-сетка, awww live-превью, `--warm`/`--restore` на старте),
  `lock-screen.sh` (us-раскладка перед hyprlock), `chrome-focus.sh`,
  `screenshot.sh` (grim/slurp → `~/Pictures/Screenshots` + wl-copy),
  `screen-record.sh` (gpu-screen-recorder, fallback wf-recorder; Ctrl+Print —
  монитор, Ctrl+Shift+Print — область через freeze hyprpicker+slurp, повторный
  хоткей останавливает через SIGINT; waybar `custom/screenrecord` показывает таймер.
  Важно: фоновые дети внутри lock-секции запускаются с `9>&-`, иначе унаследованный
  flock держится всю запись и toggle/stop молча не срабатывает),
  `clipboard-menu` (бинарь на Rust из `rust/clipboard-menu`, cliphist-история
  по Super+C: GTK4-окно `dev.clipboard.menu`, поиск, превью изображений,
  вставка в предыдущее окно через Ctrl+V/Ctrl+Shift+V, fallback Shift+Insert;
  повторный Super+C закрывает уже открытое окно по pid из `hyprctl clients`),
  конфиг gammastep (geoclue2). Автологин без
  greeter-окна; пароль только на `Super+L`/`hyprlock`.
- `rust/clipboard-menu` — исходники меню буфера обмена (gtk4-rs, cairo-рендер,
  обычный `gtk4::Window` без GtkApplication). Сборка: `cargo build --release`
  в `rust/clipboard-menu`, затем `cp target/release/clipboard-menu
  overlay/home/.local/bin/` + фрагментарный синк бандла. НЕ возвращать
  GtkApplication и GtkSearchEntry: регистрация на D-Bus стоит ~280 мс,
  иконка search-entry сканирует icon-theme ещё ~200 мс — это и была причина
  медленного открытия; `GSK_RENDERER=cairo` выставляется в коде (vulkan/gl
  на NVIDIA +150 мс первого кадра). Тайминги: `CLIPBOARD_MENU_TIMING=1`.
- `install.sh` — запускается из live-ISO от root, стирает выбранный
  диск и ставит всё. Имя пользователя/hostname/часовой пояс спрашивает
  или берёт из `RA_USERNAME`, `RA_HOSTNAME`, `RA_TZ`. После развёртки
  бандла переписывает все `/home/<старое>` на `/home/<новый>`.
  Оффлайн-режим: если рядом `repo/archline.db.tar.gz` — пакеты ставятся из
  локального пула (выбор через промпт или `RA_REPO=local|online`); AUR
  в пуле уже бинарные, yay не собирается; официальные зеркала в режиме
  пула отключаются, чтобы не развести версии.
- `sync-repo.sh` — на рабочей системе (не на ISO) собирает `repo/`:
  `pactree -su` замыкание `pacman.txt` → `pacman -Sw` в кэшdir →
  `makepkg` для `aur.txt` → `repo-add`. Плюс `extras/oh-my-zsh.tar.gz`
  для оффлайн-развёртки шелла. `repo/` и `extras/` в `.gitignore`.
- Пакеты: `packages/pacman.txt`, `packages/aur.txt`.

Проверка:
- `bash tests/run.sh` — e2e: collect → бандл → симуляция деплоя, логика
  install.sh (source с `RA_FUNCS_ONLY=1`, главный флоу под гардом),
  ссылки lua → .local/bin, валидность пакетных списков. Тесты не меняют
  committed-бандл и gsettings; падают, если committed-бандл отстал от свежего collect.
- `bash -n install.sh collect.sh sync-repo.sh`, shellcheck `-S warning`
- `Hyprland --verify-config` напрямую в живой сессии не запускать: verify
  исполняет top-level `hl.exec_cmd` (`gsettings`); в `tests/run.sh` он изолирован.
- После точечных правок синхронизировать бандл фрагментарно: распаковать
  `dotfiles/home.tar.gz` во временный каталог, заменить только затронутые
  файлы из `overlay/home` и упаковать обратно. Живая система может содержать
  конфиги, которые не переносятся в бандл; полный `./collect.sh` нужен только
  для осознанного полного снапшота. В любом случае проверить, что в бандл не
  просочились `/home/<имя>`: `tar -xzf dotfiles/home.tar.gz` в tmp и
  `grep -rn '/home/'`.

С Lua-конфигом `hyprctl dispatch` принимает Lua: `hyprctl dispatch 'hl.dsp.focus({ workspace = 1 })'`.
