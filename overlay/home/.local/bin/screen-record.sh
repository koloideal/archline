#!/usr/bin/env bash
set -u

state_dir="${XDG_RUNTIME_DIR:-/tmp}/archline-screenrecord"
pid_file="$state_dir/pid"
path_file="$state_dir/path"
mode_file="$state_dir/mode"
backend_file="$state_dir/backend"
started_file="$state_dir/started"
lock_file="$state_dir/lock"
log_file="$state_dir/recorder.log"
mkdir -p "$state_dir"
chmod 700 "$state_dir" 2>/dev/null || true

videos_dir() {
    local videos
    if [[ -n "${SCREEN_RECORD_DIR:-}" ]]; then
        videos="${SCREEN_RECORD_DIR%/}"
    else
        videos="$(xdg-user-dir VIDEOS 2>/dev/null || true)"
        videos="${videos%/}"
        if [[ -z "$videos" || "$videos" == "$HOME" ]]; then
            videos="$HOME/Videos"
        fi
        videos="$videos/Screenrecordings"
    fi
    printf '%s\n' "$videos"
}

output_dir() {
    local dir
    dir="$(videos_dir)"
    mkdir -p "$dir"
    printf '%s\n' "$dir"
}

unique_file() {
    local dir base file i
    dir="$(output_dir)"
    base="$dir/screenrecording-$(date +%Y-%m-%d_%H-%M-%S).mp4"
    file="$base"
    for i in {1..99}; do
        [[ ! -e "$file" ]] && break
        file="${base%.mp4}-$i.mp4"
    done
    printf '%s\n' "$file"
}

notify_error() {
    notify-send -u critical 'Запись экрана' "$1" 2>/dev/null || true
}

read_state_pid() {
    [[ -f "$pid_file" ]] || return 1
    local pid
    pid="$(cat "$pid_file" 2>/dev/null || true)"
    [[ "$pid" =~ ^[0-9]+$ ]] || return 1
    printf '%s\n' "$pid"
}

recorder_running() {
    local pid cmdline
    pid="$(read_state_pid)" || return 1
    [[ -r "/proc/$pid/cmdline" ]] || return 1
    cmdline="$(tr '\0' ' ' < "/proc/$pid/cmdline" 2>/dev/null || true)"
    [[ "$cmdline" == *gpu-screen-recorder* || "$cmdline" == *wf-recorder* ]]
}

clear_state() {
    rm -f "$pid_file" "$path_file" "$mode_file" "$backend_file" "$started_file"
}

lock_state() {
    exec 9>"$lock_file"
    flock -n 9 || exit 0
}

focused_monitor() {
    hyprctl monitors -j 2>/dev/null | jq -r '(.[] | select(.focused) | .name) // .[0].name' 2>/dev/null | head -n 1
}

default_resolution() {
    local width height
    read -r width height < <(hyprctl monitors -j 2>/dev/null | jq -r '.[] | select(.focused == true) | "\(.width) \(.height)"' 2>/dev/null)
    if [[ "${width:-0}" =~ ^[0-9]+$ && "${height:-0}" =~ ^[0-9]+$ ]] && (( width > 3840 || height > 2160 )); then
        printf '3840x2160\n'
    else
        printf '0x0\n'
    fi
}

get_rectangles() {
    local active_workspace
    active_workspace="$(hyprctl monitors -j 2>/dev/null | jq -r '.[] | select(.focused == true) | .activeWorkspace.id' 2>/dev/null | head -n 1)"
    [[ -n "$active_workspace" ]] || return 1
    hyprctl monitors -j 2>/dev/null | jq -r --arg ws "$active_workspace" '
        .[] | select(.activeWorkspace.id == ($ws | tonumber)) |
        . as $m | ($m.width / $m.scale | floor) as $w | ($m.height / $m.scale | floor) as $h |
        if $m.transform == 1 or $m.transform == 3 then "\($m.x),\($m.y) \($h)x\($w)"
        else "\($m.x),\($m.y) \($w)x\($h)" end' 2>/dev/null
    hyprctl clients -j 2>/dev/null | jq -r --arg ws "$active_workspace" '
        .[] | select(.workspace.id == ($ws | tonumber)) |
        "\(.at[0]),\(.at[1]) \(.size[0])x\(.size[1])"' 2>/dev/null
}

# monitor:NAME when the selection covers a monitor exactly, otherwise region:WxH+X+Y.
select_capture_target() {
    local rects picker_pid='' selection rc
    rects="$(get_rectangles)"
    [[ -n "$rects" ]] || return 1

    if command -v hyprpicker >/dev/null 2>&1; then
        hyprpicker -r -z -q >/dev/null 2>&1 9>&- &
        picker_pid=$!
        sleep 0.12
    fi

    selection="$(printf '%s\n' "$rects" | slurp -d \
        -b '#282828aa' -c '#fe8019ff' -s '#fe801933' -B '#fe801955' -w 2 2>/dev/null)"
    rc=$?
    if [[ -n "$picker_pid" ]]; then
        kill "$picker_pid" 2>/dev/null || true
    fi
    (( rc == 0 )) || return 1
    [[ -n "$selection" ]] || return 1
    [[ "$selection" =~ ^(-?[0-9]+),(-?[0-9]+)[[:space:]]([0-9]+)x([0-9]+)$ ]] || return 1

    local sw sh sx sy
    sx="${BASH_REMATCH[1]}"
    sy="${BASH_REMATCH[2]}"
    sw="${BASH_REMATCH[3]}"
    sh="${BASH_REMATCH[4]}"

    # A near-click snaps to the window/monitor rectangle under the cursor.
    if (( sw * sh < 20 )); then
        local rect rx ry rw rh area best_area=0
        local best_x='' best_y='' best_w='' best_h=''
        while IFS= read -r rect; do
            [[ "$rect" =~ ^(-?[0-9]+),(-?[0-9]+)[[:space:]]([0-9]+)x([0-9]+)$ ]] || continue
            rx="${BASH_REMATCH[1]}"
            ry="${BASH_REMATCH[2]}"
            rw="${BASH_REMATCH[3]}"
            rh="${BASH_REMATCH[4]}"
            area=$((rw * rh))
            if (( sx >= rx && sx < rx + rw && sy >= ry && sy < ry + rh )) &&
                (( best_area == 0 || area < best_area )); then
                best_x="$rx" best_y="$ry" best_w="$rw" best_h="$rh"
                best_area="$area"
            fi
        done <<< "$rects"
        if (( best_area > 0 )); then
            sx="$best_x" sy="$best_y" sw="$best_w" sh="$best_h"
        fi
    fi

    local monitor
    monitor="$(hyprctl monitors -j 2>/dev/null | jq -r --argjson x "$sx" --argjson y "$sy" --argjson w "$sw" --argjson h "$sh" '
        .[] | . as $m | ($m.width / $m.scale | floor) as $mw | ($m.height / $m.scale | floor) as $mh |
        (if $m.transform == 1 or $m.transform == 3 then [$mh, $mw] else [$mw, $mh] end) as $dims |
        select($m.x == $x and $m.y == $y and $dims[0] == $w and $dims[1] == $h) | .name' 2>/dev/null | head -n 1)"
    if [[ -n "$monitor" ]]; then
        printf 'monitor:%s\n' "$monitor"
        return 0
    fi

    printf 'region:%dx%d%+d%+d\n' "$sw" "$sh" "$sx" "$sy"
}

gsr_ready() {
    local kms
    command -v gpu-screen-recorder >/dev/null 2>&1 || return 1
    kms="$(command -v gsr-kms-server 2>/dev/null || true)"
    [[ -n "$kms" ]] || return 1
    getcap "$kms" 2>/dev/null | grep -q 'cap_sys_admin'
}

render_node_for_card() {
    local card base link node
    card="$(gpu-screen-recorder --info 2>/dev/null | awk -F'|' '$1 == "card_path" { print $2; exit }')"
    if [[ -n "$card" ]]; then
        for link in /dev/dri/by-path/*-render; do
            [[ -e "$link" ]] || continue
            base="${link%-render}"
            if [[ -e "$base" && "$(readlink -f "$base")" == "$card" ]]; then
                readlink -f "$link"
                return 0
            fi
        done
    fi
    for node in /dev/dri/renderD*; do
        [[ -e "$node" ]] || continue
        printf '%s\n' "$node"
        return 0
    done
    return 1
}

parse_region() {
    local geom="$1"
    [[ "$geom" =~ ^([0-9]+)x([0-9]+)([+-][0-9]+)([+-][0-9]+)$ ]] || return 1
    region_w="${BASH_REMATCH[1]}"
    region_h="${BASH_REMATCH[2]}"
    region_x="${BASH_REMATCH[3]#+}"
    region_y="${BASH_REMATCH[4]#+}"
}

start_one_backend() {
    local backend="$1" target="$2" file="$3"
    local monitor geom resolution node
    : > "$log_file"
    printf 'backend=%s target=%s file=%s\n' "$backend" "$target" "$file" >> "$log_file"

    case "$backend" in
        gsr)
            local args=()
            case "$target" in
                monitor:*)
                    monitor="${target#monitor:}"
                    resolution="$(default_resolution)"
                    args=(-w "$monitor" -s "$resolution")
                    ;;
                region:*)
                    geom="${target#region:}"
                    args=(-w "$geom")
                    ;;
                *) return 1 ;;
            esac
            gpu-screen-recorder "${args[@]}" \
                -k auto -f 60 -fm cfr -fallback-cpu-encoding yes \
                -cursor yes -o "$file" >> "$log_file" 2>&1 9>&- &
            ;;
        wf)
            local args=(-f "$file" -r 60)
            case "$target" in
                monitor:*)
                    monitor="${target#monitor:}"
                    args+=(-o "$monitor")
                    ;;
                region:*)
                    geom="${target#region:}"
                    parse_region "$geom" || return 1
                    args+=(-g "$region_x,$region_y ${region_w}x$region_h")
                    ;;
                *) return 1 ;;
            esac
            if ffmpeg -hide_banner -encoders 2>/dev/null | grep -q 'h264_vaapi'; then
                node="$(render_node_for_card 2>/dev/null || true)"
                [[ -n "$node" ]] && args+=(-c h264_vaapi -d "$node")
            fi
            wf-recorder "${args[@]}" >> "$log_file" 2>&1 9>&- &
            ;;
        *) return 1 ;;
    esac

    local pid=$! i
    for i in $(seq 1 30); do
        if ! kill -0 "$pid" 2>/dev/null; then
            return 1
        fi
        if [[ -e "$file" ]]; then
            started_pid="$pid"
            return 0
        fi
        sleep 0.1
    done

    kill -INT "$pid" 2>/dev/null || true
    sleep 0.2
    kill -9 "$pid" 2>/dev/null || true
    return 1
}

start_recording() {
    local mode="$1" target file pid backends backend started_backend=''
    lock_state

    if recorder_running; then
        stop_recording_locked
        return 0
    fi
    clear_state

    case "$mode" in
        full)
            local mon
            mon="$(focused_monitor)"
            [[ -n "$mon" ]] || { notify_error 'Не удалось определить монитор'; return 1; }
            target="monitor:$mon"
            ;;
        area)
            target="$(select_capture_target)" || return 0
            ;;
        *) return 2 ;;
    esac

    file="$(unique_file)"
    backends=()
    gsr_ready && backends+=(gsr)
    command -v wf-recorder >/dev/null 2>&1 && backends+=(wf)
    if (( ${#backends[@]} == 0 )); then
        notify_error 'Не найден gpu-screen-recorder или wf-recorder'
        return 1
    fi

    for backend in "${backends[@]}"; do
        started_pid=''
        if start_one_backend "$backend" "$target" "$file"; then
            pid="$started_pid"
            started_backend="$backend"
            break
        fi
        rm -f "$file"
    done

    if [[ -z "$started_backend" ]]; then
        notify_error 'Не удалось начать запись. Лог: ~/.cache или runtime recorder.log'
        return 1
    fi

    printf '%s\n' "$pid" > "$pid_file"
    printf '%s\n' "$file" > "$path_file"
    printf '%s\n' "$mode" > "$mode_file"
    printf '%s\n' "$started_backend" > "$backend_file"
    date +%s > "$started_file"

    local mode_text='монитор'
    [[ "$mode" == area ]] && mode_text='область'
    local hotkey='Ctrl+Print'
    [[ "$mode" == area ]] && hotkey='Ctrl+Shift+Print'
    notify-send -t 1800 'Запись экрана началась' "$mode_text · $hotkey ещё раз — остановить" 2>/dev/null || true
    printf '%s\n' "$file"
}

stop_recording_locked() {
    local pid path backend count
    pid="$(read_state_pid 2>/dev/null || true)"
    if [[ -z "$pid" ]] || ! recorder_running; then
        clear_state
        return 1
    fi

    path="$(cat "$path_file" 2>/dev/null || true)"
    backend="$(cat "$backend_file" 2>/dev/null || printf 'unknown')"
    kill -INT "$pid" 2>/dev/null || true

    count=0
    while kill -0 "$pid" 2>/dev/null && (( count < 60 )); do
        sleep 0.1
        count=$((count + 1))
    done

    if kill -0 "$pid" 2>/dev/null; then
        kill -9 "$pid" 2>/dev/null || true
        notify_error 'Рекордер пришлось убить принудительно: файл может быть повреждён'
    fi

    clear_state
    [[ -n "$path" && -s "$path" ]] || return 1

    (
        preview="${path%.mp4}-preview.png"
        icon_args=()
        if ffmpeg -y -ss 0.1 -i "$path" -frames:v 1 -q:v 2 "$preview" -loglevel error 2>/dev/null; then
            icon_args=(-i "$preview")
        fi
        action="$(notify-send -t 10000 "${icon_args[@]}" \
            -A 'default=Открыть' \
            'Запись экрана сохранена' "$path" 2>/dev/null || true)"
        if [[ "$action" == 'default' ]]; then
            xdg-open "$path" >/dev/null 2>&1 &
        fi
        rm -f "$preview"
    ) 9>&- &
    printf '%s\n' "$path"
}

stop_recording() {
    lock_state
    stop_recording_locked
}

format_elapsed() {
    local total="$1" h m s
    h=$((total / 3600))
    m=$(((total % 3600) / 60))
    s=$((total % 60))
    if (( h > 0 )); then
        printf '%d:%02d:%02d' "$h" "$m" "$s"
    else
        printf '%02d:%02d' "$m" "$s"
    fi
}

json_status() {
    if ! recorder_running; then
        jq -cn '{text:"", class:"hidden"}'
        return 0
    fi
    local now started elapsed mode backend path timestr text tooltip
    now="$(date +%s)"
    started="$(cat "$started_file" 2>/dev/null || printf '%s' "$now")"
    [[ "$started" =~ ^[0-9]+$ ]] || started="$now"
    elapsed=$((now - started))
    (( elapsed >= 0 )) || elapsed=0
    mode="$(cat "$mode_file" 2>/dev/null || printf 'record')"
    backend="$(cat "$backend_file" 2>/dev/null || printf 'unknown')"
    path="$(cat "$path_file" 2>/dev/null || true)"
    timestr="$(format_elapsed "$elapsed")"
    text="● $timestr"
    tooltip="Запись: $mode · $backend\n$path\nЛКМ — остановить, ПКМ — открыть папку"
    jq -cn --arg text "$text" --arg tooltip "$tooltip" --arg class 'recording' \
        '{text:$text, tooltip:$tooltip, class:$class}'
}

waybar_loop() {
    while :; do
        json_status
        sleep 1
    done
}

status_human() {
    if recorder_running; then
        json_status
    else
        printf 'inactive\n'
    fi
}

open_dir() {
    xdg-open "$(output_dir)" >/dev/null 2>&1 &
}

case "${1:-}" in
    full|area) start_recording "$1" ;;
    stop) stop_recording ;;
    status) status_human ;;
    waybar) waybar_loop ;;
    open-dir) open_dir ;;
    *)
        echo "usage: $0 [full|area|stop|status|waybar|open-dir]" >&2
        exit 2
        ;;
esac
