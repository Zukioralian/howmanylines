#!/usr/bin/env python3
"""Build the static howmanylines site for GitHub Pages.

Reads programs.toml and data/<program>/*.json snapshots, writes site/
with the same interface as the server (server/web), but all data in one
data.json. Checking a repository, suggestions and the admin page need a
server, so the static build marks them unavailable instead of faking them.
"""

import hashlib
import json
import re
import shutil
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WEB = ROOT / "server" / "web"
SITE = ROOT / "site"
DATA_LANGUAGES = {"JSON", "JSON with Comments", "YAML", "TOML", "XML", "INI", "CSV"}


def code_lines(snapshot):
    if snapshot.get("code_total"):
        return snapshot["code_total"]["code"]
    return sum(
        n["code"]
        for name, n in snapshot.get("languages", {}).items()
        if name not in DATA_LANGUAGES
    )


def load_projects():
    catalog = tomllib.loads((ROOT / "programs.toml").read_text())["program"]
    projects, history = [], {}
    for entry in catalog:
        name = entry["name"]
        snapshots = []
        folder = ROOT / "data" / name
        if folder.is_dir():
            for path in sorted(folder.glob("*.json")):
                try:
                    snapshots.append(json.loads(path.read_text()))
                except (OSError, json.JSONDecodeError):
                    continue
        snapshots.sort(key=lambda s: s.get("date", 0))
        project = {
            "project": name,
            "category": entry.get("category", ""),
            "url": entry.get("url", ""),
            "mirror": entry.get("mirror"),
            "archived": bool(entry.get("archived")),
            "update": entry.get("update", "commit"),
        }
        if snapshots:
            latest = snapshots[-1]
            for key in ("commit", "date", "total", "code_total", "data_total", "languages"):
                if key in latest:
                    project[key] = latest[key]
            history[name] = [
                {"date": s["date"], "commit": s["commit"], "code": code_lines(s)}
                for s in snapshots
            ]
        projects.append(project)
    return projects, history


def badge_svg(name, code):
    label, value = "howmanylines", f"{code:,} строк кода".replace(",", " ")
    width = 70 + 7 * len(value)
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="20">'
        f'<rect width="{width}" height="20" rx="4" fill="#111111"/>'
        f'<text x="8" y="14" font-family="sans-serif" font-size="11" fill="#fff">{label}</text>'
        f'<text x="76" y="14" font-family="sans-serif" font-size="11" fill="#fff">{value}</text>'
        "</svg>"
    )


def patch_app_js(source):
    # Data comes from one static file instead of the server API.
    source = source.replace(
        'const api = "/api/v1/";',
        'let staticData;\nasync function loadStatic() {\n'
        '  if (!staticData) staticData = await (await fetch("data.json")).json();\n'
        "  return staticData;\n}",
    )
    source = re.sub(
        r"async function load\(path\) \{.*?\n\}",
        """async function load(path) {
  const data = await loadStatic();
  if (path === "projects") return data.projects;
  const match = path.match(/^projects\\/(.+?)(\\/history)?$/);
  if (match) {
    const name = decodeURIComponent(match[1]);
    if (match[2]) return data.history[name] || [];
    const project = data.projects.find((p) => p.project === name);
    if (project) return project;
  }
  throw Error("Не удалось получить данные.");
}""",
        source,
        flags=re.S,
    )
    # Compare reads both projects from the static list.
    source = source.replace(
        "const [left, right] = await load(`compare?a=${url(a)}&b=${url(b)}`);",
        "const left = projects.find((p) => p.project === a),\n"
        "    right = projects.find((p) => p.project === b);",
    )
    # No server: checking, suggestions and admin are honestly unavailable.
    unavailable = """function checkPage() {
  view.innerHTML = `<article class="detail"><a class="back" href="#">${icon("back")}Рейтинг</a>
    <h1>Проверить репозиторий</h1>
    <p class="summary">Эта версия сайта статическая, она публикуется на GitHub Pages из уже собранных замеров. Проверка своего репозитория, заявки в рейтинг и админка требуют сервера и здесь недоступны.</p>
    <p>Предложить проект можно через issue в репозитории: <a href="https://github.com/Zukioralian/howmanylines/issues">github.com/Zukioralian/howmanylines</a>.</p></article>`;
}
function adminPage() { checkPage(); }"""
    source = re.sub(
        r"function checkPage\(\) \{.*?\n\}\n\nasync function adminPage\(token\) \{.*?\n\}\n",
        unavailable + "\n",
        source,
        flags=re.S,
    )
    source = source.replace('await adminPage(token)', "adminPage()")
    # Badges are static files next to the page.
    source = source.replace('href="/badge/${url(name)}.svg"', 'href="badge/${url(name)}.svg"')
    source = source.replace('src="/badge/${url(name)}.svg"', 'src="badge/${url(name)}.svg"')
    # The POST helper only served check/suggestions/admin.
    source = re.sub(r"async function post\(path, data, admin\) \{.*?\n\}\n", "", source, flags=re.S)
    return source


def patch_index(source, version=""):
    # Relative paths: Pages serves the site under /howmanylines/.
    # The version query busts the browser cache when css/js change,
    # so a stale stylesheet never meets fresh markup.
    source = source.replace('href="/mark.svg"', 'href="mark.svg"')
    source = source.replace('href="/style.css"', f'href="style.css?v={version}"')
    source = source.replace('src="/app.js"', f'src="app.js?v={version}"')
    source = source.replace('src="/mark.svg"', 'src="mark.svg"')
    source = source.replace('src="/layers.svg"', 'src="layers.svg"')
    source = source.replace(
        '<a href="/api/v1/projects">Открыть данные JSON</a>',
        '<a href="data.json">Открыть данные JSON</a>',
    )
    source = source.replace(
        '<a href="/api/v1/projects">Данные рейтинга в JSON</a>',
        '<a href="data.json">Данные рейтинга в JSON</a>',
    )
    source = source.replace(
        "Небольшие проекты проверяем каждые 90 минут, крупные ставим в очередь в 02:00 UTC, Chromium по\n          воскресеньям.",
        "Небольшие проекты проверяем каждый час, крупные раз в день в 03:17 UTC, Chromium по\n          воскресеньям. Сайт статический и пересобирается после каждого сбора данных.",
    )
    return source


def main():
    projects, history = load_projects()
    if SITE.exists():
        shutil.rmtree(SITE)
    SITE.mkdir()
    for name in ("mark.svg", "layers.svg", "cyrillic.woff2", "latin.woff2", "OFL.txt"):
        shutil.copy(WEB / name, SITE / name)
    # Fonts are referenced from the site root on the server; Pages adds a prefix.
    (SITE / "style.css").write_text(
        (WEB / "style.css").read_text().replace("url(/", "url(")
    )
    version = hashlib.sha256(
        (SITE / "style.css").read_bytes() + (WEB / "app.js").read_bytes()
    ).hexdigest()[:10]
    (SITE / "index.html").write_text(
        patch_index((WEB / "index.html").read_text(), version)
    )
    (SITE / "app.js").write_text(patch_app_js((WEB / "app.js").read_text()))
    (SITE / "data.json").write_text(
        json.dumps({"projects": projects, "history": history}, ensure_ascii=False)
    )
    badges = SITE / "badge"
    badges.mkdir()
    for project in projects:
        if project.get("total"):
            (badges / f"{project['project']}.svg").write_text(
                badge_svg(project["project"], code_lines(project))
            )
    measured = sum(1 for p in projects if p.get("total"))
    print(f"site/: {len(projects)} projects, {measured} measured, "
          f"{sum(len(v) for v in history.values())} snapshots")
    return 0


if __name__ == "__main__":
    sys.exit(main())
