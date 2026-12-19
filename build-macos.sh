#!/bin/bash
# Compila e instala o Playlist DL num Mac com Apple Silicon (M1–M4).
#
# Uso, no Terminal, dentro da pasta do projeto:
#     bash build-macos.sh
#
# Com --ci (usado pelo GitHub Actions) ele não instala dependências nem
# copia o app para Aplicativos: só compila e gera o .app e o .dmg.
#
# Na primeira vez ele instala o que falta (Ferramentas de Linha de Comando
# da Apple, Homebrew, ffmpeg, yt-dlp, node e Rust) e pode pedir a senha do
# Mac. Depois gera "Playlist DL.app", copia para Aplicativos e cria um .dmg
# em dist/.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
cd "$ROOT"

say() { printf '\n\033[1;35m==> %s\033[0m\n' "$*"; }
fail() { printf '\n\033[1;31mErro: %s\033[0m\n' "$*" >&2; exit 1; }

[ "$(uname -s)" = "Darwin" ] || fail "este script é para macOS."
[ "$(uname -m)" = "arm64" ] || fail "este script é para Mac com chip Apple (M1–M4)."
[ "$(id -u)" -ne 0 ] || fail "rode sem sudo: bash build-macos.sh"
CI_MODE=0
[ "${1:-}" = "--ci" ] && CI_MODE=1

if [ "$CI_MODE" = 0 ]; then

# 1. Ferramentas de Linha de Comando da Apple (compilador e linker).
if ! xcode-select -p >/dev/null 2>&1; then
    say "Instalando as Ferramentas de Linha de Comando da Apple"
    xcode-select --install || true
    fail "conclua a instalação na janela que abriu e rode este script de novo."
fi

# 2. Homebrew.
if [ -x /opt/homebrew/bin/brew ]; then
    eval "$(/opt/homebrew/bin/brew shellenv)"
elif ! command -v brew >/dev/null 2>&1; then
    say "Instalando o Homebrew (vai pedir a senha do Mac)"
    /bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"
    eval "$(/opt/homebrew/bin/brew shellenv)"
fi

# 3. Programas usados pelo app (o deno resolve os desafios do YouTube).
say "Instalando ffmpeg, yt-dlp e deno pelo Homebrew"
brew install ffmpeg yt-dlp deno

# 4. Rust.
if [ -f "$HOME/.cargo/env" ]; then . "$HOME/.cargo/env"; fi
if ! command -v cargo >/dev/null 2>&1; then
    say "Instalando o Rust"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    . "$HOME/.cargo/env"
fi
fi # CI_MODE

# 5. Compilação.
VERSION="$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)"
export CARGO_TARGET_DIR="$ROOT/target"
say "Compilando o Playlist DL $VERSION (na primeira vez leva uns 5–10 minutos)"
cargo build --release -p playlist-dl -p playlist-dl-cli

# 6. Pacote .app.
say "Montando o Playlist DL.app"
APP="$ROOT/dist/Playlist DL.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$CARGO_TARGET_DIR/release/playlist-dl" "$APP/Contents/MacOS/"
cp "$CARGO_TARGET_DIR/release/playlist-dl-cli" "$APP/Contents/MacOS/"

ICONSET="$(mktemp -d)/AppIcon.iconset"
mkdir -p "$ICONSET"
SRC="$ROOT/packaging/playlist-dl-1024.png"
for s in 16 32 128 256 512; do
    sips -z $s $s "$SRC" --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
    sips -z $((s * 2)) $((s * 2)) "$SRC" --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
rm -rf "$(dirname "$ICONSET")"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Playlist DL</string>
    <key>CFBundleDisplayName</key><string>Playlist DL</string>
    <key>CFBundleIdentifier</key><string>app.playlistdl.PlaylistDL</string>
    <key>CFBundleExecutable</key><string>playlist-dl</string>
    <key>CFBundleIconFile</key><string>AppIcon</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$VERSION</string>
    <key>CFBundleDevelopmentRegion</key><string>pt-BR</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.music</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

# Assinatura local ("ad-hoc"): o macOS exige alguma assinatura para rodar
# programas em chips Apple. Não é a assinatura paga de desenvolvedor.
codesign --force --deep --sign - "$APP"

# 7. Instala em Aplicativos.
if [ "$CI_MODE" = 0 ]; then
DEST=/Applications
[ -w "$DEST" ] || { DEST="$HOME/Applications"; mkdir -p "$DEST"; }
say "Instalando em $DEST"
rm -rf "$DEST/Playlist DL.app"
cp -R "$APP" "$DEST/"
else
DEST="$ROOT/dist"
fi

# 8. Imagem .dmg, para copiar para outros Macs.
say "Criando o .dmg"
DMG="$ROOT/dist/Playlist-DL-$VERSION-macos-arm64.dmg"
STAGE="$(mktemp -d)"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Aplicativos"
rm -f "$DMG"
hdiutil create -volname "Playlist DL" -srcfolder "$STAGE" -ov -format UDZO "$DMG" >/dev/null
rm -rf "$STAGE"

say "Pronto!"
echo "  App instalado: $DEST/Playlist DL.app (abra pelo Launchpad ou pela pasta Aplicativos)"
echo "  Imagem para outros Macs: $DMG"
echo "  Linha de comando: \"$DEST/Playlist DL.app/Contents/MacOS/playlist-dl-cli\" --help"
