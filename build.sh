#!/bin/sh
# devai build helper (manual operator tooling, ratified by operator word 06.11):
#   ./build.sh            -> debug build
#   ./build.sh --release  -> release build
# Resulting binaries are copied into ./bin/ (git-ignored except .keep), so
# `bin/devai` / `bin/devai-ui` are the canonical launch paths and a stale
# ./target/... binary can never masquerade as fresh after a schema bump.
set -eu

PROFILE="debug"
CARGO_FLAGS=""
ANDROID=0
for arg in "$@"; do
    case "$arg" in
        --release) PROFILE="release"; CARGO_FLAGS="--release" ;;
        --android) ANDROID=1 ;;
        -h|--help)
            echo "usage: ./build.sh [--release] [--android]"; 
            echo "  --android  собрать APK (arm64) и положить его в ./bin/devai-ui.apk";
            echo "             нужны JDK 21, Android SDK/NDK — пути задаёт scripts/android-env.sh";
            exit 0 ;;
        *) echo "build.sh: unknown argument: $arg" >&2; exit 2 ;;
    esac
done

# Android: сборка APK. Окружение (SDK, NDK, JDK 21, отдельный rustup) — в scripts/android-env.sh,
# рецепт тот же, что в cashcrash: init проекта при первом запуске, затем arm64 APK.
if [ "$ANDROID" = 1 ]; then
    . ./scripts/android-env.sh
    command -v cargo-tauri >/dev/null 2>&1 || { echo "build.sh: нет cargo-tauri (cargo install tauri-cli)" >&2; exit 1; }
    [ -d crates/devai-ui/gen/android ] || ( cd crates/devai-ui && cargo tauri android init --ci )
    # Схема приглашения и http внутри домашней сети (task 01a1bf78): правки в
    # сгенерированном проекте применяются здесь, до сборки.
    bash scripts/android-pair.sh
    # Подпись: без ключа Gradle отдаёт *-unsigned.apk, который телефон не поставит.
    bash scripts/android-signing.sh
    ( cd crates/devai-ui && cargo tauri android build --apk --target aarch64 )
    # Схема `devai://pair` обязана оказаться в манифесте собранного проекта:
    # иначе сканирование снова уйдёт в браузер, а APK будет бесполезен.
    grep -q 'android:scheme="devai"' crates/devai-ui/gen/android/app/src/main/AndroidManifest.xml || {
        echo "build.sh: схема devai не попала в AndroidManifest.xml (plugins.deep-link)" >&2
        exit 1
    }
    apk_src="crates/devai-ui/gen/android/app/build/outputs/apk/universal/release/app-universal-release.apk"
    [ -f "$apk_src" ] || { echo "build.sh: APK не найден: $apk_src" >&2; exit 1; }
    mkdir -p bin
    cp "$apk_src" "bin/.devai-ui.apk.$$" && mv -f "bin/.devai-ui.apk.$$" bin/devai-ui.apk
    echo "bin/devai-ui.apk <- $apk_src"
    exit 0
fi

# 1) Фронт: зависимости и сборка ассетов ДО cargo — Tauri встраивает dist в бинарь
# на этапе компиляции, поэтому устаревший node_modules или пустой dist даёт либо
# нерезолвленный импорт в dev-режиме, либо бинарь без ассетов (07.11:
# @tauri-apps/plugin-dialog не был установлен после мержа → оверлей вместо окна).
FRONT="crates/devai-ui/frontend"
if [ -d "$FRONT" ]; then
    need_install=0
    [ -d "$FRONT/node_modules/vite" ] || need_install=1
    if [ "$need_install" = 0 ] && [ "$FRONT/package.json" -nt "$FRONT/node_modules" ]; then
        need_install=1
    fi
    if [ "$need_install" = 1 ]; then
        echo "build.sh: ставлю зависимости фронта (npm install)"
        ( cd "$FRONT" && npm install --no-audit --no-fund )
    fi
    echo "build.sh: собираю фронт (vite build)"
    ( cd "$FRONT" && node node_modules/vite/bin/vite.js build )
fi

cargo build --workspace $CARGO_FLAGS

mkdir -p bin
for b in devai devai-ui; do
    if [ -f "target/$PROFILE/$b" ]; then
        # Атомарная подмена: cp поверх РАБОТАЮЩЕГО бинаря даёт ETXTBSY
        # («Text file busy») и валит весь скрипт (set -eu). Копируем рядом
        # и переименовываем — работающий процесс держит старый inode.
        tmp="bin/.$b.new.$$"
        if cp "target/$PROFILE/$b" "$tmp" && mv -f "$tmp" "bin/$b"; then
            echo "bin/$b <- target/$PROFILE/$b"
        else
            rm -f "$tmp"
            echo "build.sh: не удалось обновить bin/$b (занят?) — продолжаю" >&2
        fi
    fi
done
# Стабильная копия для ЖИВОГО сервера: `devai demon`, запущенный из ./bin/devai
# или target/, держит inode, который пересборка заменяет, — и тогда запускать
# роли нечем («no platform runner binary»: так задача парковалась по тормозу).
# build.sh обновляет и ~/.local/bin/devai, чтобы раннер было где найти.
if mkdir -p "$HOME/.local/bin" 2>/dev/null; then
    tmp="$HOME/.local/bin/.devai.new.$$"
    if cp "bin/devai" "$tmp" && mv -f "$tmp" "$HOME/.local/bin/devai"; then
        echo "~/.local/bin/devai <- bin/devai (стабильный путь для devai demon)"
    else
        rm -f "$tmp"
    fi
fi
echo "built ($PROFILE). launch: ./bin/devai-ui  (with vite on 127.0.0.1:1420 for debug)"
