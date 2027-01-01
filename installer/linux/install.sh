#!/bin/sh
# Adds HomeLib to the applications menu of the current user. Linux also takes the window icon from there.
# The program stays in this folder. With --remove the menu entry and the icon are deleted.
set -eu

id=io.github.alfeg.homelib # The same as app_id in src/ui/mod.rs.
here=$(cd "$(dirname "$0")" && pwd)
data=${XDG_DATA_HOME:-$HOME/.local/share}
entry=$data/applications/$id.desktop
icon=$data/icons/hicolor/256x256/apps/$id.png

if [ "${1:-}" = --remove ]; then
    rm -f "$entry" "$icon"
    echo "HomeLib убран из меню приложений. Программа, настройки и книги остались на месте."
else
    mkdir -p "$(dirname "$entry")" "$(dirname "$icon")"
    cp "$here/homelib.png" "$icon"
    {
        grep -v '^Exec=' "$here/$id.desktop"
        echo "Exec=\"$here/homelib\""
    } > "$entry"
    echo "Готово: HomeLib есть в меню приложений. Не удаляйте и не переносите папку $here"
fi
