#!/usr/bin/env python3
"""Вшить сборку страницы в один HTML.

Зачем: на телефоне webview получает файлы сборки через свою схему Tauri и
молча отказывается исполнять отдельный скрипт (не тот тип ответа, нужный для
исполняемого файла). Один документ без внешних запросов снимает этот класс
проблем.

ВАЖНО: вшитый скрипт ставится в КОНЕЦ body. В head он исполняется до того, как
разметка разобрана, `#app` ещё не существует — Vue монтируется в никуда, и
экран остаётся с текстом «загружается…» (живой факт 26.11).
"""
import re
from pathlib import Path

dist = Path(__file__).resolve().parent.parent / "frontend" / "dist"
index = dist / "index.html"
html = index.read_text(encoding="utf-8")

code_parts = []


def take_script(match: "re.Match[str]") -> str:
    src = match.group(1).lstrip("./")
    path = dist / src
    if not path.is_file():
        return match.group(0)
    code = path.read_text(encoding="utf-8").replace("</script", "<\\/script")
    code_parts.append(code)
    return ""


html = re.sub(r'<script[^>]*src="([^"]+)"[^>]*></script>', take_script, html)


def take_style(match: "re.Match[str]") -> str:
    href = match.group(1).lstrip("./")
    path = dist / href
    if not path.is_file():
        return match.group(0)
    return "<style>\n" + path.read_text(encoding="utf-8") + "\n</style>"


html = re.sub(r'<link[^>]*rel="stylesheet"[^>]*href="([^"]+)"[^>]*>', take_style, html)

if code_parts:
    bundle = "\n".join(code_parts)
    html = html.replace("</body>", f"<script>\n{bundle}\n</script>\n</body>")

index.write_text(html, encoding="utf-8")
print(f"страница вшита в один файл: {len(html)} байт")
