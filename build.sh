#!/usr/bin/env bash
# 交叉编译 Windows x64，出 dist/QuickFile.zip：单文件 exe + config.toml。
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DIST="$ROOT/dist"
WHAT="${1:-msvc}"
say() { printf '\033[36m==>\033[0m %s\n' "$*"; }
die() { echo "$*" >&2; exit 1; }
cd "$ROOT"
mkdir -p "$DIST"
case "$WHAT" in
  msvc)
    command -v cargo-xwin >/dev/null 2>&1 || die "缺少 cargo-xwin（cargo install cargo-xwin --version 0.19.2 --locked）"
    say "编译（x86_64-pc-windows-msvc，静态 CRT）"
    cargo xwin build --locked --release --target x86_64-pc-windows-msvc
    SRC="target/x86_64-pc-windows-msvc/release/QuickFile.exe"
    ;;
  gnu)
    command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1 || die "缺少 mingw-w64"
    say "编译（x86_64-pc-windows-gnu）"
    CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
      cargo build --release --target x86_64-pc-windows-gnu
    SRC="target/x86_64-pc-windows-gnu/release/QuickFile.exe"
    ;;
  *) die "用法: $0 [msvc|gnu]" ;;
esac
[ -f "$SRC" ] || die "没找到产物：$SRC"
STAGE="$DIST/pkg"
rm -rf "$STAGE" && mkdir -p "$STAGE"
cp "$SRC" "$STAGE/QuickFile.exe"
cp config/config.toml "$STAGE/config.toml"
rm -f "$DIST/QuickFile.zip"
cd "$STAGE"
python3 - "$DIST/QuickFile.zip" <<'PY'
import sys, zipfile
with zipfile.ZipFile(sys.argv[1], "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    for f in ("QuickFile.exe", "config.toml"):
        z.write(f)
PY
say "完成"
python3 - "$DIST/QuickFile.zip" <<'PY'
import sys, zipfile
with zipfile.ZipFile(sys.argv[1]) as z:
    for i in z.infolist():
        print("    %-24s %8.1f KB" % (i.filename, i.file_size / 1024))
PY
