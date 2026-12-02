#!/bin/bash
hyprctl dispatch 'hl.dsp.window.float({ action = "toggle" })'
sleep 0.05

floating=$(hyprctl activewindow -j | jq -r '.floating')
[ "$floating" != "true" ] && exit 0

# логический (с учётом scale) размер сфокусированного монитора
read -r mw mh < <(hyprctl monitors -j | jq -r '.[] | select(.focused) | "\((.width/.scale)|floor) \((.height/.scale)|floor)"')

# бокс 16:9: высота 60% монитора, ширина выводится; на узких мониторах ограничивается
h=$(( mh * 60 / 100 ))
w=$(( h * 16 / 9 ))
maxw=$(( mw * 80 / 100 ))
if [ "$w" -gt "$maxw" ]; then
    w=$maxw
    h=$(( w * 9 / 16 ))
fi

hyprctl dispatch "hl.dsp.window.resize({ x = $w, y = $h })"
sleep 0.05
hyprctl dispatch 'hl.dsp.window.center()'
