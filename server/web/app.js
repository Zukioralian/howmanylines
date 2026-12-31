const $ = (selector) => document.querySelector(selector);
const view = $("#view"),
  query = $("#query"),
  results = $("#results");
const number = (n) => n.toLocaleString("ru-RU");
const date = (seconds) =>
  new Date(seconds * 1000).toLocaleString("ru-RU", { dateStyle: "medium", timeStyle: "short" });
const esc = (text) => String(text).replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
const url = encodeURIComponent;
const api = "/api/v1/";
const paths = {
  Fetch: "M3 4h18v16H3z M7 9l3 3-3 3m6 0h4",
  "Визуализаторы и музыка": "M3 10v4m4-9v14m5-17v20m5-15v10m4-7v4",
  "Терминальные игрушки":
    "M7 6h10q3 0 4 6l1 5q-1 5-7-1H9q-6 6-7 1l1-5q1-6 4-6 M6 11h4m-2-2v4m7-1h.2m2-2h.2",
  Часы: "M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0M12 6v6l4 2",
  Мониторы: "M2 13h5l3-9 4 16 3-7h5",
  "Композиторы и WM": "M3 3h18v18H3zM11 3v18m0-9h10",
  "Бары и шеллы": "M3 4h18v16H3zM3 9h18M6 6.5h1",
  Лаунчеры: "M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z",
  Терминалы: "M5 6l6 6-6 6m8 0h7",
  "Файловые менеджеры": "M2 5h7l2 3h11l-2 12H2zM3 12h18",
  Большие: "M2 7l10-5 10 5-10 5zM2 12l10 5 10-5M2 17l10 5 10-5",
  next: "m9 6 6 6-6 6",
  back: "m11 5-7 7 7 7M4 12h16",
  compare: "M8 4v16M4 8l4-4 4 4m4-4v16m-4-4 4 4 4-4",
  down: "M4 6h11M4 12h8M4 18h5m9-9v11m-3-3 3 3 3-3",
  link: "M7 17 19 5M9 5h10v10",
};
const icon = (key) =>
  `<svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="${paths[key] || paths["Большие"]}"/></svg>`;
const colors = {
  C: "#111",
  "C++": "#444",
  Rust: "#666",
  Go: "#888",
  Shell: "#333",
  Nim: "#999",
  Python: "#555",
  JavaScript: "#aaa",
  TypeScript: "#222",
  Lua: "#777",
  Zig: "#bbb",
};
const lang = (name, plain = false) =>
  plain
    ? `<span class="language"><i style="background:${colors[name] || "#999"}"></i>${esc(name)}</span>`
    : `<a class="language" href="#language/${url(name)}"><i style="background:${colors[name] || "#999"}"></i>${esc(name)}</a>`;
const languages = (p) => Object.entries(p.languages).sort((a, b) => b[1].code - a[1].code);
// Data and config formats: counted apart from code, never in the ranking.
const dataLanguages = new Set(["JSON", "JSON with Comments", "YAML", "TOML", "XML", "INI", "CSV"]);
const isData = (name) => dataLanguages.has(name);
// Snapshots from before the split have no code_total/data_total: derive both
// from the language breakdown so old measurements rank correctly too.
const splitTotal = (p, data) => {
  const stored = data ? p.data_total : p.code_total;
  if (stored) return stored;
  const sum = { code: 0, comments: 0, blank: 0, files: 0 };
  for (const [name, n] of Object.entries(p.languages || {}))
    if (isData(name) === data) for (const key in sum) sum[key] += n[key] || 0;
  return sum;
};
const codeTotal = (p) => splitTotal(p, false);
const dataTotal = (p) => splitTotal(p, true);
const codeLanguages = (p) => languages(p).filter(([name]) => !isData(name));
const dataOnlyLanguages = (p) => languages(p).filter(([name]) => isData(name));
const title = (p) => `${esc(p.project)}${p.archived ? '<small class="archive">Архив</small>' : ""}`;
const back = (c) => `<a class="back" href="#category/${url(c)}">${icon("back")}${esc(c)}</a>`;
const gotoProject = (name) => `#project/${url(name)}`;
const compared = (a, b) => `#compare/${url(a.project)}/${url(b.project)}`;
let projects = [],
  categories = [],
  current = "",
  ascending = false,
  revision = 0;
let refresh;
const themeButton = $("#theme");
const applyTheme = () => {
  const dark = document.documentElement.dataset.theme === "dark";
  themeButton.textContent = dark ? "☀" : "☾";
  themeButton.title = dark ? "Светлая тема" : "Тёмная тема";
};
themeButton.onclick = () => {
  const dark = document.documentElement.dataset.theme !== "dark";
  document.documentElement.dataset.theme = dark ? "dark" : "";
  try { localStorage.setItem("howmanylines-theme", dark ? "dark" : "light"); } catch {}
  applyTheme();
};
applyTheme();
let sortMode = "code";
const growthCache = new Map();
async function growthOf(p) {
  if (growthCache.has(p.project)) return growthCache.get(p.project);
  let value = null;
  try {
    const points = await load("projects/" + url(p.project) + "/history");
    if (points.length > 1) {
      const cutoff = points.at(-1).date - 30 * 86400;
      const base = [...points].reverse().find((q) => q.date <= cutoff) || points[0];
      if (base !== points.at(-1)) value = points.at(-1).code - base.code;
    }
  } catch {}
  growthCache.set(p.project, value);
  return value;
}

async function load(path) {
  const response = await fetch(api + path);
  if (!response.ok)
    throw Error(
      response.status === 429
        ? "Слишком много запросов. Повторите через минуту."
        : "Не удалось получить данные.",
    );
  return response.json();
}

function ranking(category) {
  clearTimeout(refresh);
  current = categories.includes(category) ? category : categories[0];
  const group = projects.filter((p) => p.category === current);
  const ready = group.filter((p) => p.total);
  if (sortMode === "name") ready.sort((a, b) => a.project.localeCompare(b.project, "ru"));
  else if (sortMode === "growth") ready.sort((a, b) => (b.growth ?? -Infinity) - (a.growth ?? -Infinity));
  else ready.sort((a, b) => codeTotal(b).code - codeTotal(a).code);
  const max = Math.max(...ready.map((p) => codeTotal(p).code), 1);
  const rows = ready.map((p, i) => {
    const primary = codeLanguages(p)[0]?.[0];
    const code = codeTotal(p);
    return `<a class="row" href="${gotoProject(p.project)}">
      <span class="rank">${i + 1}</span><strong>${title(p)}</strong>
      <span class="primary">${primary ? lang(primary, true) : "Нет кода"}</span>
      <span class="size"><span class="track"><i style="width:${(100 * code.code) / max}%"></i></span><b>${number(code.code)}</b></span>
      <span class="files">${sortMode === "growth" ? (p.growth == null ? '<span class="growth">нет данных</span>' : `<span class="growth ${p.growth > 0 ? "pos" : p.growth < 0 ? "neg" : ""}">${p.growth > 0 ? "+" : ""}${number(p.growth)}</span>`) : number(code.files)}</span>${icon("next")}</a>`;
  });
  if (ascending) rows.reverse();
  for (const p of group.filter((p) => !p.total)) {
    rows.push(
      `<a class="row pending" href="${gotoProject(p.project)}"><span></span><strong>${title(p)}</strong><span>Пока нет замера</span>${icon("next")}</a>`,
    );
  }
  view.innerHTML = `<div class="layout"><aside><h2>Категории</h2><div class="categories">${categories
    .map(
      (c) =>
        `<a href="#category/${url(c)}" ${c === current ? 'aria-current="page"' : ""}>${icon(c)}<span>${esc(c)}</span><small>${projects.filter((p) => p.category === c).length}</small></a>`,
    )
    .join("")}</div></aside>
    <section><div class="toolbar"><h2>${esc(current)}</h2>
    <div class="sortbar">${[["code", "По строкам"], ["growth", "Рост за 30 дней"], ["name", "По имени"]].map(([m, label]) => `<button data-sort="${m}" aria-pressed="${sortMode === m}">${label}</button>`).join("")}</div>
    ${ready.length >= 2 ? `<a class="button" href="${compared(ready[0], ready[1])}">${icon("compare")}Сравнить</a>` : ""}</div>
    <div class="sheet"><div class="row labels"><span>№</span><span>Проект</span><span class="primary">Язык</span><button id="sort" class="${ascending ? "asc" : ""}" title="Сортировать по ${ascending ? "убыванию" : "возрастанию"}">Строки кода ${icon("down")}</button><span class="files">Файлы</span></div>${rows.join("")}</div>
    <p class="note">${ready.length ? "Длина полосы показывает объём кода относительно лидера категории. Данные и конфиги (JSON, YAML и подобные) в рейтинг не входят." : "Места в рейтинге появятся после первого замера."} <a href="#method">Как считаем</a></p></section></div>`;
  view.querySelectorAll("[data-sort]").forEach((button) => {
    button.onclick = async () => {
      sortMode = button.dataset.sort;
      if (sortMode === "growth") {
        await Promise.all(ready.map(async (p) => { p.growth = await growthOf(p); }));
      }
      ranking(current);
    };
  });
  $("#sort").onclick = () => {
    ascending = !ascending;
    ranking(current);
    $("#sort").focus({ preventScroll: true });
  };
  if (group.some((p) => !p.total && p.update === "commit")) {
    refresh = setTimeout(async () => {
      if (document.hidden) return;
      const token = revision;
      try {
        const list = await load("projects");
        if (token !== revision) return;
        projects = list;
        ranking(current);
      } catch {
        /* Keep the last successful ranking visible until navigation. */
      }
    }, 30000);
  }
  const active = $(".categories [aria-current]");
  if (active) active.parentNode.scrollLeft = active.offsetLeft - active.parentNode.offsetLeft - 14;
}

function graph(points) {
  if (!points.length) return "";
  const first = points[0],
    last = points.at(-1);
  const values = points.map((p) => p.code),
    min = Math.min(...values),
    max = Math.max(...values);
  const x = (p) =>
    points.length === 1 ? 300 : 12 + (576 * (p.date - first.date)) / Math.max(1, last.date - first.date);
  const y = (p) => (max === min ? 83 : 146 - (125 * (p.code - min)) / (max - min));
  const line = points.map((p) => `${x(p)},${y(p)}`).join(" ");
  const bw = Math.max(2, Math.min(42, 560 / points.length));
  const bars = points.map((p) => {
    const h = max === min ? 62 : 8 + (117 * (p.code - min)) / (max - min);
    return `<rect class="bar" x="${x(p) - bw / 2}" y="${146 - h}" width="${bw}" height="${h}" rx="2" fill="#111"><title>${date(p.date)}: ${number(p.code)}</title></rect>`;
  }).join("");
  const diff = last.code - first.code;
  return `<section class="graph"><h2>История кода</h2>
    <div class="summary">${points.length === 1 ? "Первый замер. Следующая точка появится после нового коммита." : `Изменение за период: <b>${diff > 0 ? "+" : ""}${number(diff)}</b>`}</div>
    <div class="chart-toggle"><button data-chart="bars" aria-pressed="true">Столбцы</button><button data-chart="line" aria-pressed="false">Линия</button></div>
    <svg class="plot" viewBox="0 0 600 165" role="img" aria-label="Строки кода: от ${first.code} до ${last.code}">
      <path d="M0 21H600M0 83H600M0 146H600" stroke="currentColor" opacity="0.25" stroke-dasharray="4 5"/>
      <g class="chart-bars">${bars}</g>
      <g class="chart-line" hidden><polyline points="${line}" fill="none" stroke="#111" stroke-linejoin="round" stroke-width="3"/>
      ${points.map((p) => `<circle cx="${x(p)}" cy="${y(p)}" r="${points.length > 80 ? 2 : 5}" fill="#111"><title>${date(p.date)}: ${number(p.code)}</title></circle>`).join("")}</g>
    </svg><div class="axis"><span>${date(first.date)}<b>${number(first.code)}</b></span>${points.length > 1 ? `<span>${date(last.date)}<b>${number(last.code)}</b></span>` : ""}</div>
    ${
      points.length > 1
        ? `<details><summary>Все замеры (${points.length})</summary>${points
            .slice()
            .reverse()
            .map(
              (p) =>
                `<p>${date(p.date)} <code>${esc(p.commit.slice(0, 8))}</code> <b>${number(p.code)}</b></p>`,
            )
            .join("")}</details>`
        : ""
    }</section>`;
}

const metrics = (p) => {
  const code = codeTotal(p),
    data = dataTotal(p);
  return [
    ["Строки кода", code.code],
    ["Данные и конфиги", data.code],
    ["Комментарии", code.comments],
    ["Пустые", code.blank],
    ["Файлы кода", code.files],
    ["Файлы данных", data.files],
  ];
};
const sources = (p) =>
  `<a href="${esc(p.url)}">Репозиторий ${icon("link")}</a>${p.mirror ? ` <a href="${esc(p.mirror)}">Зеркало ${icon("link")}</a>` : ""}`;
async function detail(name, token) {
  const path = "projects/" + url(name);
  const [p, points] = await Promise.all([load(path), load(path + "/history")]);
  if (token !== revision) return;
  const other = projects.find((q) => q.category === p.category && q.project !== name && q.total);
  const heading = `${back(p.category)}<div class="toolbar"><h1>${title(p)}</h1>${other && p.total ? `<a class="button" href="${compared(p, other)}">${icon("compare")}Сравнить</a>` : ""}</div>`;
  if (!p.total) {
    view.innerHTML = `<article>${heading}<p>Первого замера ещё нет. ${p.update === "commit" ? "Сканер проверяет проект каждые 90 минут." : p.update === "weekly" ? "Сканер проверяет проект по воскресеньям." : "Сканер проверяет проект ночью."}</p>${sources(p)}</article>`;
    return;
  }
  view.innerHTML = `<article class="detail">${heading}
    <div class="meta">${sources(p)}<span>Коммит <code title="${p.commit}">${p.commit.slice(0, 10)}</code></span><span>Замер: ${date(p.date)}</span></div>
    <div class="metrics sheet">${metrics(p).map(([label, value]) => `<div>${label}<strong>${number(value)}</strong></div>`).join("")}</div>
    <div class="breakdown">${graph(points)}<section><h2>Языки</h2><div class="summary">Строки по языкам, данные и конфиги отдельно</div>
    <h3>Код</h3>
    ${
      codeLanguages(p)
        .map(([name, n]) => `<div class="language-row">${lang(name)}<b>${number(n.code)}</b></div>`)
        .join("") || "Нет распознанных файлов кода"
    }
    ${
      dataOnlyLanguages(p).length
        ? `<h3>Данные и конфиги</h3>${dataOnlyLanguages(p)
            .map(([name, n]) => `<div class="language-row">${lang(name)}<b>${number(n.code)}</b></div>`)
            .join("")}`
        : ""
    }</section></div>
    <div class="badge"><a href="/badge/${url(name)}.svg"><img alt="Бейдж ${esc(name)}" src="/badge/${url(name)}.svg"></a><a href="#method">Методика подсчёта</a></div></article>`;
}

function languagePage(name) {
  const rows = projects
    .filter((p) => p.languages?.[name])
    .map((p) => ({ p, n: p.languages[name] }))
    .sort((a, b) => b.n.code - a.n.code);
  const total = rows.reduce((sum, r) => sum + r.n.code, 0);
  const data = isData(name);
  view.innerHTML = `<article class="detail"><a class="back" href="#">${icon("back")}Рейтинг</a>
    <h1>${lang(name)}</h1>
    <p class="summary">Проектов с этим ${data ? "форматом" : "языком"}: ${rows.length}. Всего строк: ${number(total)}.${data ? " Данные и конфиги в рейтинг кода не входят." : ""}</p>
    <div class="sheet">${rows.map(({ p, n }, i) => `<a class="row" href="${gotoProject(p.project)}">
      <span class="rank">${i + 1}</span><strong>${title(p)}</strong>
      <span class="primary">${esc(p.category)}</span>
      <span class="size"><span class="track"><i style="width:${(100 * n.code) / (rows[0]?.n.code || 1)}%"></i></span><b>${number(n.code)}</b></span>
      <span class="files">${(() => { const whole = (data ? dataTotal(p) : codeTotal(p)).code; return whole ? ((100 * n.code) / whole).toFixed(1) + "%" : ""; })()}</span>${icon("next")}</a>`).join("") || "<p>Нет проектов с этим языком</p>"}</div>
    <p class="note">Процент справа: доля ${data ? "формата в данных и конфигах" : "языка в коде"} проекта.</p></article>`;
}

document.addEventListener("click", (e) => {
  const button = e.target.closest("[data-chart]");
  if (!button) return;
  const section = button.closest(".graph");
  section.querySelectorAll("[data-chart]").forEach((b) => b.setAttribute("aria-pressed", b === button));
  section.querySelector(".chart-bars").hidden = button.dataset.chart !== "bars";
  section.querySelector(".chart-line").hidden = button.dataset.chart !== "line";
});

async function compare(a, b, token) {
  const [left, right] = await load(`compare?a=${url(a)}&b=${url(b)}`);
  if (token !== revision) return;
  const options = projects.filter((p) => p.category === left.category && p.total);
  const choose = (selected, other) =>
    `<select aria-label="Проект ${selected === a ? 1 : 2}">${options.map((p) => `<option value="${esc(p.project)}" ${p.project === selected ? "selected" : ""} ${p.project === other ? "disabled" : ""}>${esc(p.project)}${p.archived ? " (архив)" : ""}</option>`).join("")}</select>`;
  const row = (label, l, r) =>
    `<div class="pair"><span>${label}</span>${[l, r].map((n, i) => `<b>${number(n)}<span class="track"><i style="width:${(100 * n) / (Math.max(l, r) || 1)}%;background:${i ? "#888" : "#111"}"></i></span></b>`).join("")}</div>`;
  const names = new Set([...Object.keys(left.languages), ...Object.keys(right.languages)]);
  const byKind = (data) =>
    Array.from(names)
      .filter((name) => isData(name) === data)
      .sort((x, y) => (right.languages[y]?.code || 0) + (left.languages[y]?.code || 0) - ((right.languages[x]?.code || 0) + (left.languages[x]?.code || 0)))
      .map((name) => row(esc(name), left.languages[name]?.code || 0, right.languages[name]?.code || 0))
      .join("");
  const leftMetrics = metrics(left),
    rightMetrics = metrics(right);
  view.innerHTML = `<article>${back(left.category)}<h1>Сравнение</h1><div class="pair pick"><span>Проекты</span>${choose(a, b)}${choose(b, a)}</div>
    ${leftMetrics.map(([label, value], i) => row(label, value, rightMetrics[i][1])).join("")}
    <h2>Код по языкам</h2>${byKind(false)}
    ${byKind(true) ? `<h2>Данные и конфиги</h2>${byKind(true)}` : ""}
    <div class="pair"><span>Карточки</span>${[left, right].map((p) => `<a href="${gotoProject(p.project)}">${esc(p.project)}</a>`).join("")}</div></article>`;
  const [one, two] = view.querySelectorAll("select");
  one.onchange = two.onchange = () => {
    location.hash = `compare/${url(one.value)}/${url(two.value)}`;
  };
}

function closeSearch() {
  results.hidden = true;
  query.value = "";
}
query.oninput = () => {
  const q = query.value.trim().toLowerCase();
  const found = projects.filter((p) => p.project.toLowerCase().includes(q)).slice(0, 8);
  results.innerHTML =
    found
      .map((p) => `<a href="${gotoProject(p.project)}">${title(p)}<small>${esc(p.category)}</small></a>`)
      .join("") || "<p>Нет такого проекта</p>";
  results.hidden = !q;
};
query.onkeydown = (e) => {
  if (e.key === "Enter" && !results.hidden) results.querySelector("a")?.click();
  if (e.key === "ArrowDown" && !results.hidden) {
    e.preventDefault();
    results.querySelector("a")?.focus();
  }
};
results.onclick = closeSearch;
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") closeSearch();
  if (e.key === "/" && document.activeElement !== query) {
    e.preventDefault();
    query.focus();
  }
});
document.addEventListener("click", (e) => {
  if (!e.target.closest(".search")) closeSearch();
});


async function post(path, data, admin) {
  const response = await fetch(api + path, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...(admin ? { "X-Howmanylines-Admin": "1" } : {}) },
    body: JSON.stringify(data),
  });
  const value = await response.json().catch(() => ({}));
  if (!response.ok) {
    const err = Error(value.error || "Запрос не удался");
    err.value = value;
    err.status = response.status;
    throw err;
  }
  return value;
}

function checkPage() {
  view.innerHTML = `<article class="detail"><a class="back" href="#">${icon("back")}Рейтинг</a>
    <h1>Проверить репозиторий</h1>
    <p class="summary">Вставьте ссылку на публичный Git-репозиторий, посчитаем строки тем же сканером, что и рейтинг. Лимит размера: 500 МБ. В рейтинг репозиторий сам не попадёт, для этого есть форма предложения ниже.</p>
    <form id="check-form" class="form sheet">
      <label>Ссылка на репозиторий<input name="url" type="url" required placeholder="https://github.com/owner/repository" autocomplete="off"></label>
      <button class="button" type="submit">Посчитать строки</button>
      <p class="form-status" role="status"></p>
    </form>
    <div id="check-result"></div>
    <h2>Предложить в рейтинг</h2>
    <p class="summary">Заявку посмотрит администратор. Если репозиторий уже в рейтинге или уже предложен, форма скажет об этом сразу.</p>
    <form id="suggest-form" class="form sheet">
      <label>Ссылка на репозиторий<input name="url" type="url" required placeholder="https://github.com/owner/repository" autocomplete="off"></label>
      <label>Название, если отличается от имени репозитория<input name="name" maxlength="80" autocomplete="off"></label>
      <label>Категория<input name="category" maxlength="80" list="category-list" placeholder="Например: Терминалы" autocomplete="off"></label>
      <datalist id="category-list">${categories.map((c) => `<option value="${esc(c)}">`).join("")}</datalist>
      <label>Комментарий<textarea name="comment" maxlength="500" rows="3"></textarea></label>
      <button class="button" type="submit">Отправить заявку</button>
      <p class="form-status" role="status"></p>
    </form></article>`;
  const checkForm = $("#check-form");
  checkForm.onsubmit = async (e) => {
    e.preventDefault();
    const status = checkForm.querySelector(".form-status");
    const button = checkForm.querySelector("button");
    button.disabled = true;
    status.textContent = "Скачиваем снимок и считаем, для большого репозитория это может занять минуту…";
    $("#check-result").innerHTML = "";
    try {
      const p = await post("check", { url: checkForm.url.value });
      status.textContent = "";
      $("#check-result").innerHTML = `<div class="metrics sheet">${metrics(p).map(([label, value]) => `<div>${label}<strong>${number(value)}</strong></div>`).join("")}</div>
        <p class="summary">Коммит <code>${esc((p.commit || "").slice(0, 10))}</code>, скачано ${(p.downloaded_bytes / 1048576).toFixed(1)} МБ из лимита 500 МБ.</p>
        <h3>Код по языкам</h3>${codeLanguages(p).map(([name, n]) => `<div class="language-row"><span>${esc(name)}</span><b>${number(n.code)}</b></div>`).join("") || "Нет распознанных файлов кода"}
        ${dataOnlyLanguages(p).length ? `<h3>Данные и конфиги</h3>${dataOnlyLanguages(p).map(([name, n]) => `<div class="language-row"><span>${esc(name)}</span><b>${number(n.code)}</b></div>`).join("")}` : ""}`;
    } catch (err) {
      status.innerHTML = err.value?.project
        ? `${esc(err.message)}: <a href="${gotoProject(err.value.project)}">${esc(err.value.project)}</a> (${esc(err.value.category)})`
        : esc(err.message);
    } finally {
      button.disabled = false;
    }
  };
  const suggestForm = $("#suggest-form");
  suggestForm.onsubmit = async (e) => {
    e.preventDefault();
    const status = suggestForm.querySelector(".form-status");
    const button = suggestForm.querySelector("button");
    button.disabled = true;
    try {
      await post("suggestions", {
        url: suggestForm.url.value,
        name: suggestForm.name.value,
        category: suggestForm.category.value,
        comment: suggestForm.comment.value,
      });
      status.textContent = "Заявка отправлена, администратор посмотрит её в админке.";
      suggestForm.reset();
    } catch (err) {
      status.innerHTML = err.value?.project
        ? `${esc(err.message)}: <a href="${gotoProject(err.value.project)}">${esc(err.value.project)}</a>`
        : esc(err.message);
    } finally {
      button.disabled = false;
    }
  };
}

async function adminPage(token) {
  let items;
  try {
    items = await load("admin/suggestions");
  } catch (err) {
    if (token !== revision) return;
    view.innerHTML = `<article class="detail"><h1>Админка</h1>
      <form id="login-form" class="form sheet">
        <label>Пароль администратора<input name="password" type="password" required autocomplete="current-password"></label>
        <button class="button" type="submit">Войти</button>
        <p class="form-status" role="status"></p>
      </form></article>`;
    const form = $("#login-form");
    form.onsubmit = async (e) => {
      e.preventDefault();
      try {
        await post("admin/login", { password: form.password.value });
        render();
      } catch (err) {
        form.querySelector(".form-status").textContent = err.message;
      }
    };
    return;
  }
  if (token !== revision) return;
  const pending = items.filter((i) => i.status === "pending");
  const done = items.filter((i) => i.status !== "pending");
  const row = (i) => `<div class="sheet suggestion" data-id="${esc(i.id)}">
      <p><a href="${esc(i.url)}">${esc(i.url)}</a> <small>${date(i.created)} · ${esc(i.status)}</small></p>
      ${i.comment ? `<p>${esc(i.comment)}</p>` : ""}
      ${i.status === "pending" ? `<div class="form">
        <label>Название<input name="name" value="${esc(i.name)}" maxlength="80"></label>
        <label>Категория<input name="category" value="${esc(i.category)}" maxlength="80" list="category-list"></label>
        <label>Обновление<select name="update"><option value="commit">commit, каждые 90 минут</option><option value="daily">daily, ночью</option><option value="weekly">weekly, по воскресеньям</option></select></label>
        <div><button class="button" data-action="approve">Одобрить в рейтинг</button>
        <button class="button" data-action="reject">Отклонить</button></div>
        <p class="form-status" role="status"></p></div>` : `<p>${esc(i.name)} · ${esc(i.category)}</p>`}
    </div>`;
  view.innerHTML = `<article class="detail"><h1>Админка</h1>
    <p class="summary">Заявок ждут решения: ${pending.length}. Одобренная сразу пишется в programs.toml и появляется в рейтинге, первый замер подтянется фоном.</p>
    <p><button class="button" id="logout">Выйти</button></p>
    <datalist id="category-list">${categories.map((c) => `<option value="${esc(c)}">`).join("")}</datalist>
    <h2>Новые заявки</h2>${pending.map(row).join("") || "<p>Новых заявок нет</p>"}
    <h2>Обработанные</h2>${done.map(row).join("") || "<p>Пока пусто</p>"}</article>`;
  $("#logout").onclick = async () => {
    await post("admin/logout", {}, true).catch(() => {});
    render();
  };
  view.querySelectorAll(".suggestion [data-action]").forEach((button) => {
    button.onclick = async () => {
      const box = button.closest(".suggestion");
      const status = box.querySelector(".form-status");
      button.disabled = true;
      try {
        await post(`admin/suggestions/${box.dataset.id}/${button.dataset.action}`, {
          name: box.querySelector("[name=name]").value,
          category: box.querySelector("[name=category]").value,
          update: box.querySelector("[name=update]").value,
        }, true);
        render();
      } catch (err) {
        status.textContent = err.message;
        button.disabled = false;
      }
    };
  });
}

async function render() {
  const token = ++revision;
  clearTimeout(refresh);
  closeSearch();
  try {
    const [route, a, b] = location.hash.slice(1).split("/").map(decodeURIComponent);
    const home = !route || route === "category";
    $(".hero").hidden = !home;
    $("#ranking").classList.toggle("active", route !== "method" && route !== "check" && route !== "admin");
    $("#method-link").classList.toggle("active", route === "method");
    $("#check-link").classList.toggle("active", route === "check");
    if (route === "method") {
      view.replaceChildren($("#method").content.cloneNode(true));
      if (!projects.length) projects = await load("projects");
    } else {
      if (!projects.length || home) {
        const list = await load("projects");
        if (token !== revision) return;
        projects = list;
        categories = [...new Set(projects.map((p) => p.category))];
        $("#summary").textContent = `Открытых проектов в рейтинге: ${list.length}. Категорий: ${categories.length}.`;
      }
      if (route === "check") checkPage();
      else if (route === "admin") await adminPage(token);
      else if (route === "language") languagePage(a);
      else if (route === "project") await detail(a, token);
      else if (route === "compare") await compare(a, b, token);
      else ranking(a);
    }
    if (token !== revision) return;
    document.title = `${home ? current : view.querySelector("h1").textContent} | howmanylines`;
    window.scrollTo(0, 0);
    view.focus({ preventScroll: true });
  } catch (e) {
    if (token !== revision) return;
    view.innerHTML = `<article><h1>Данные недоступны</h1><p>${esc(e.message)}</p><button class="button" id="retry">Повторить</button> <a href="#">К рейтингу</a></article>`;
    $("#retry").onclick = render;
  }
}
window.addEventListener("hashchange", render);
render();
