#!/usr/bin/env bash
# Выпуск форка duty-herdr с этой станции: сборка, latest.json, пакет pacman,
# репозиторий pacman и GitHub Release.
#
# Использование: scripts/release-local.sh <тег> [--install] [--dry-run] [--build-only] [--notes-file ФАЙЛ]
#   <тег>        duty-v<cargo-версия>[.N], например duty-v0.9.5 или duty-v0.9.5.1
#   --install    после выпуска поставить бинарник в ~/.local/bin/herdr
#   --dry-run    напечатать шаги без сборки и публикации
#   --build-only собрать всё в .local/release/<тег> и остановиться перед
#                gh release (без проверок gh и тега); с --install несовместим
#   --notes-file заметки выпуска; без него — git log от прошлого тега duty-v*
#
# Окружение: ZIG (путь к zig 0.16.0), CARGO_BUILD_JOBS (необязательно).
#
# Активы не содержат путей станции: rustc получает --remap-path-prefix для
# домашнего каталога, RUSTUP_HOME, CARGO_HOME (исходники crates
# и git-зависимостей) и корня дерева, сборка идёт в отдельный target/dist;
# в .BUILDINFO пакета builddir и startdir заменяются на /build и /startdir,
# перечень installed пакетов станции удаляется, PACKAGER — quiet-lab.
# Бинарник и .BUILDINFO проверяются на домашний каталог, CARGO_HOME
# и имена каталогов реестра.
set -euo pipefail

REPO_SLUG="quiet-lab/duty-herdr"

usage() {
    sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
}

tag=""
install_local=0
dry_run=0
build_only=0
notes_file=""
while [ $# -gt 0 ]; do
    case "$1" in
        --install) install_local=1 ;;
        --dry-run) dry_run=1 ;;
        --build-only) build_only=1 ;;
        --notes-file)
            [ $# -ge 2 ] || usage
            notes_file="$2"
            shift
            ;;
        -h | --help) usage ;;
        -*) echo "неизвестный ключ: $1" >&2; usage ;;
        *)
            [ -z "$tag" ] || usage
            tag="$1"
            ;;
    esac
    shift
done
[ -n "$tag" ] || usage
if [ "$build_only" -eq 1 ] && [ "$install_local" -eq 1 ]; then
    echo "--install ставит бинарник только после выпуска: с --build-only несовместим" >&2
    exit 2
fi

if ! [[ "$tag" =~ ^duty-v[0-9]+\.[0-9]+\.[0-9]+(\.[0-9]+)?$ ]]; then
    echo "тег должен иметь вид duty-v<major>.<minor>.<patch>[.N]: $tag" >&2
    exit 2
fi
pkgver="${tag#duty-v}"
pkgrel=1
root="$(git rev-parse --show-toplevel)"
cd "$root"
# Версия пакета herdr из Cargo.toml (первая строка version в разделе [package]).
cargo_version="$(awk '/^\[package\]/{p=1;next} /^\[/{p=0} p && /^version *=/{gsub(/[" ]|version=/,"");sub(/^version=/,"");print;exit}' Cargo.toml)"
[ -n "$cargo_version" ] || { echo "не найдена version в Cargo.toml" >&2; exit 1; }
if [ "$tag" != "duty-v$cargo_version" ] && ! [[ "$tag" =~ ^duty-v${cargo_version//./\.}\.[0-9]+$ ]]; then
    echo "тег $tag не соответствует версии Cargo.toml: нужен duty-v$cargo_version или duty-v$cargo_version.N" >&2
    exit 2
fi
out="$root/.local/release/$tag"

# Шаг, меняющий состояние: при --dry-run только печатается.
run() {
    if [ "$dry_run" -eq 1 ]; then
        printf '[dry-run] %q' "$1"
        shift
        printf ' %q' "$@"
        printf '\n'
    else
        "$@"
    fi
}

# Проверка: при --dry-run провал — предупреждение, иначе остановка.
check() {
    local message="$1"
    shift
    # Вывод скрывается только у проверяемой команды, сообщение печатается всегда.
    if "$@" >/dev/null 2>&1; then
        return 0
    fi
    if [ "$dry_run" -eq 1 ]; then
        echo "[dry-run] предупреждение: $message" >&2
    else
        echo "ошибка: $message" >&2
        exit 1
    fi
}

tree_is_clean() { [ -z "$(git status --porcelain)" ]; }
on_duty_branch() { [ "$(git rev-parse --abbrev-ref HEAD)" = "duty" ]; }
tag_is_free() {
    ! git rev-parse -q --verify "refs/tags/$tag" >/dev/null &&
        [ -z "$(git ls-remote --tags origin "refs/tags/$tag")" ]
}
zig_is_set() { [ -n "${ZIG:-}" ] && [ -x "$ZIG" ]; }

echo "== проверки"
check "дерево не чистое" tree_is_clean
check "текущая ветвь не duty" on_duty_branch
if [ "$build_only" -eq 0 ]; then
    check "тег $tag уже существует (локально или в origin)" tag_is_free
    check "gh не авторизован (gh auth status)" gh auth status --hostname github.com
fi
check "ZIG не задан или не исполняемый" zig_is_set

commit="$(git rev-parse HEAD)"

# Ворота как у upstream: `just check` требует Windows SDK, поэтому fmt, clippy и `just test`.
echo "== cargo fmt, clippy, just test"
run cargo fmt --check
run cargo clippy --all-targets --locked
run just test

echo "== сборка $tag ($commit)"
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
# Перечень каталогов реестра строится по скачанным исходникам: сначала fetch.
run cargo fetch --locked

# Замены путей для rustc: при нескольких совпадениях действует последняя,
# поэтому домашний каталог — первым, частные каталоги — после него. Каталог
# реестра назван по адресу источника (при подмене crates-io — адрес зеркала).
remap_flags=()
registry_dirs=()
add_remap() { remap_flags+=("--remap-path-prefix=$1=$2"); }
add_remap "$HOME" "~"
# rust-src тулчейна rustup: пути std в сообщениях паники ведут в него.
add_remap "${RUSTUP_HOME:-$HOME/.rustup}" "/rustup"
add_remap "$cargo_home" "/cargo"
add_remap "$cargo_home/git/checkouts" "/cargo/git/checkouts"
for dir in "$cargo_home"/registry/src/*/; do
    [ -d "$dir" ] || continue
    registry_dirs+=("$(basename "$dir")")
    add_remap "${dir%/}" "/cargo/registry/src/crates.io"
done
add_remap "$root" "/build/herdr"

# Флаги окружения сохраняются; CARGO_ENCODED_RUSTFLAGS разделяет флаги
# знаком 0x1f, поэтому пробелы в путях не мешают.
rustflags=()
if [ -n "${CARGO_ENCODED_RUSTFLAGS:-}" ]; then
    IFS=$'\x1f' read -r -a rustflags <<<"$CARGO_ENCODED_RUSTFLAGS"
elif [ -n "${RUSTFLAGS:-}" ]; then
    read -r -a rustflags <<<"$RUSTFLAGS"
fi
rustflags+=("${remap_flags[@]}")
encoded_rustflags="$(IFS=$'\x1f'; printf '%s' "${rustflags[*]}")"

# Свои RUSTFLAGS меняют хеш сборки: отдельный каталог не сбрасывает target/.
dist_target="$root/target/dist"
run env HERDR_BUILD_ID="$tag" HERDR_BUILD_COMMIT="$commit" \
    CARGO_TARGET_DIR="$dist_target" CARGO_ENCODED_RUSTFLAGS="$encoded_rustflags" \
    cargo build --release --locked

bin="$dist_target/release/herdr"

# Проверка актива на пути станции: домашний каталог, CARGO_HOME, имена
# каталогов реестра (в имени — адрес источника).
station_patterns() {
    printf '%s\n' "$HOME" "$cargo_home"
    if [ "${#registry_dirs[@]}" -gt 0 ]; then
        printf '%s\n' "${registry_dirs[@]}"
    fi
}
assert_no_station_paths() {
    local what="$1" file="$2" found rc=0
    if [ "$dry_run" -eq 1 ]; then
        echo "[dry-run] проверка путей станции ($what): $file"
        return 0
    fi
    # Код grep: 0 — найдено, 1 — чисто, 2 и выше — проверка не выполнена.
    found="$(grep -a -o -F -f <(station_patterns) -- "$file")" || rc=$?
    if [ "$rc" -gt 1 ] || ! [ -s "$file" ]; then
        echo "ошибка: проверка путей станции ($what) не выполнена: $file" >&2
        exit 1
    fi
    if [ "$rc" -eq 0 ]; then
        found="$(printf '%s\n' "$found" | sort | uniq -c)"
        echo "ошибка: пути станции ($what):" >&2
        printf '%s\n' "$found" >&2
        exit 1
    fi
}
assert_no_station_paths "бинарник" "$bin"
run rm -rf "$out"
run mkdir -p "$out/src" "$out/build"

echo "== бинарник и контрольная сумма"
run cp "$bin" "$out/herdr-linux-x86_64"
if [ "$dry_run" -eq 1 ]; then
    sha="<sha256 herdr-linux-x86_64>"
else
    sha="$(sha256sum "$out/herdr-linux-x86_64" | cut -d' ' -f1)"
fi

echo "== заметки выпуска"
notes_out="$out/notes.md"
if [ -n "$notes_file" ]; then
    run cp "$notes_file" "$notes_out"
else
    prev="$(git describe --tags --match 'duty-v*' --abbrev=0 2>/dev/null || true)"
    if [ -n "$prev" ]; then
        range="$prev..HEAD"
    else
        range="HEAD~20..HEAD"
    fi
    if [ "$dry_run" -eq 1 ]; then
        echo "[dry-run] git log --format='- %s' $range > $notes_out"
    else
        git log --format='- %s' "$range" >"$notes_out"
    fi
fi

echo "== latest.json"
protocol="$(sed -n 's/^pub const PROTOCOL_VERSION: u32 = \([0-9]*\);.*/\1/p' src/protocol/wire.rs)"
[ -n "$protocol" ] || { echo "не найден PROTOCOL_VERSION в src/protocol/wire.rs" >&2; exit 1; }
if [ "$dry_run" -eq 1 ]; then
    echo "[dry-run] latest.json: version=$cargo_version protocol=$protocol build_id=$tag"
else
    python3 -I - "$out" "$tag" "$cargo_version" "$protocol" "$sha" "$REPO_SLUG" <<'PY'
import json, sys
out, tag, version, protocol, sha, slug = sys.argv[1:7]
with open("distribution/latest.json", encoding="utf-8") as f:
    upstream = json.load(f)
with open(f"{out}/notes.md", encoding="utf-8") as f:
    notes = f.read().strip()
manifest = {
    "version": version,
    "build_id": tag,
    "protocol": int(protocol),
    "endpoint_generation": upstream["endpoint_generation"],
    "notes": notes,
    "assets": {
        "linux-x86_64": f"https://github.com/{slug}/releases/download/{tag}/herdr-linux-x86_64",
    },
    "sha256": {"linux-x86_64": sha},
}
with open(f"{out}/latest.json", "w", encoding="utf-8") as f:
    json.dump(manifest, f, ensure_ascii=False, indent=2)
    f.write("\n")
PY
fi

echo "== пакет pacman"
src_name="herdr-linux-x86_64-$pkgver"
run cp "$out/herdr-linux-x86_64" "$out/src/$src_name"
run cp packaging/arch/duty-herdr-bin/PKGBUILD "$out/build/PKGBUILD"
run sed -i \
    -e "s/^pkgver=.*/pkgver=$pkgver/" \
    -e "s/^pkgrel=.*/pkgrel=$pkgrel/" \
    -e "s/^sha256sums=.*/sha256sums=('$sha')/" \
    "$out/build/PKGBUILD"
# SRCDEST с готовым файлом: makepkg его не скачивает.
run env -C "$out/build" SRCDEST="$out/src" PKGDEST="$out" BUILDDIR="$out/build/work" \
    PACKAGER="quiet-lab" makepkg --force --nodeps --nocheck
pkg="duty-herdr-bin-$pkgver-$pkgrel-x86_64.pkg.tar.zst"

# makepkg пишет в .BUILDINFO builddir и startdir (пути станции) и installed
# (пакеты станции). Пакет перепаковывается по порядку create_package makepkg:
# то же время файлов, .MTREE и архив с владельцем root, сжатие zstd -9.
package_files() {
    (
        export LC_COLLATE=C
        shopt -s dotglob globstar
        printf '%s\0' **/*
    )
}
repack_clean_buildinfo() {
    local pkg_file="$1" stage="$2" epoch
    rm -rf "$stage"
    mkdir -p "$stage"
    bsdtar -xpf "$pkg_file" -C "$stage"
    epoch="$(sed -n 's/^builddate = //p' "$stage/.BUILDINFO")"
    [ -n "$epoch" ] || { echo "нет builddate в .BUILDINFO" >&2; exit 1; }
    sed -i \
        -e 's|^builddir = .*|builddir = /build|' \
        -e 's|^startdir = .*|startdir = /startdir|' \
        -e '/^installed = /d' \
        "$stage/.BUILDINFO"
    rm -f "$stage/.MTREE"
    (
        cd "$stage"
        find . -exec touch -h -d "@$epoch" {} +
        # .MTREE может попасть в перечень раньше записи: --exclude, как в makepkg.
        # shellcheck disable=SC2094
        package_files | LANG=C bsdtar --uid 0 --gid 0 --uname root --gname root \
            -cnf - --format=mtree \
            --options='!all,use-set,type,uid,gid,mode,time,size,sha256,link' \
            --null --files-from - --exclude .MTREE | gzip -c -f -n >.MTREE
        touch -d "@$epoch" .MTREE
        package_files | LANG=C bsdtar --uid 0 --gid 0 --uname root --gname root \
            --no-fflags --no-read-sparse -cnf - --null --files-from - |
            zstd -q -c -T0 -9 - >"$pkg_file.new"
    )
    mv -f "$pkg_file.new" "$pkg_file"
    rm -rf "$stage"
}
run repack_clean_buildinfo "$out/$pkg" "$out/build/repack"
if [ "$dry_run" -eq 0 ]; then
    bsdtar -xOf "$out/$pkg" .BUILDINFO >"$out/build/BUILDINFO"
fi
assert_no_station_paths ".BUILDINFO" "$out/build/BUILDINFO"

echo "== репозиторий pacman"
run env -C "$out" repo-add duty-herdr.db.tar.gz "$pkg"
# GitHub не хранит символические ссылки: копии обычными файлами.
run env -C "$out" cp --remove-destination -L duty-herdr.db.tar.gz duty-herdr.db
run env -C "$out" cp --remove-destination -L duty-herdr.files.tar.gz duty-herdr.files

if [ "$build_only" -eq 1 ]; then
    echo "готово (--build-only, без выпуска): $out"
    exit 0
fi

echo "== выпуск $tag"
# gh сам создаёт тег в origin на коммите --target; при сбое выпуск и тег
# удаляются, чтобы повтор того же тега проходил.
rollback_release() {
    echo "ошибка: выпуск $tag не создан, удаляю выпуск и тег в origin" >&2
    gh release delete "$tag" --repo "$REPO_SLUG" --yes --cleanup-tag >/dev/null 2>&1 || true
    git tag -d "$tag" >/dev/null 2>&1 || true
}
if [ "$dry_run" -eq 1 ]; then
    run gh release create "$tag" --repo "$REPO_SLUG" --target "$commit" --title "$tag" --notes-file "$out/notes.md" \
        "$out/herdr-linux-x86_64" "$out/latest.json" "$out/$pkg" \
        "$out/duty-herdr.db" "$out/duty-herdr.db.tar.gz" \
        "$out/duty-herdr.files" "$out/duty-herdr.files.tar.gz"
    echo "[dry-run] git fetch origin refs/tags/$tag:refs/tags/$tag"
else
    if ! gh release create "$tag" --repo "$REPO_SLUG" --target "$commit" --title "$tag" --notes-file "$out/notes.md" \
        "$out/herdr-linux-x86_64" \
        "$out/latest.json" \
        "$out/$pkg" \
        "$out/duty-herdr.db" \
        "$out/duty-herdr.db.tar.gz" \
        "$out/duty-herdr.files" \
        "$out/duty-herdr.files.tar.gz"; then
        rollback_release
        exit 1
    fi
    git fetch origin "refs/tags/$tag:refs/tags/$tag"
fi

# Локальная установка только после успешного выпуска.
if [ "$install_local" -eq 1 ]; then
    echo "== установка в ~/.local/bin"
    run install -Dm755 "$bin" "$HOME/.local/bin/herdr"
fi

echo "готово: $tag"
