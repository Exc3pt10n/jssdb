"use strict";

const $ = (id) => document.getElementById(id);

/** An element with properties and children. Text never becomes HTML. */
function el(tag, props = {}, ...children) {
  const e = Object.assign(document.createElement(tag), props);
  e.append(...children);
  return e;
}

function say(text, failed = false) {
  $("meldung").textContent = text;
  $("meldung").className = failed ? "fehler" : "";
}

async function ask(path, values, post = false) {
  const body = new URLSearchParams(values);
  const answer = post
    ? await fetch(path, { method: "POST", body, headers: { "X-JSSDB": "1" } })
    : await fetch(`${path}?${body}`);
  const data = await answer.json();
  if (answer.status === 401) showLogin();
  if (!answer.ok) throw Object.assign(new Error(data.fehler), { status: answer.status });
  return data;
}

/** Run something the user asked for and show what goes wrong. */
async function attempt(work) {
  try {
    await work();
  } catch (e) {
    say(e instanceof TypeError ? "Die Plattform antwortet nicht. Läuft 'jssdb app starten' noch?" : e.message, e.status !== 401);
  }
}

let app = { berichte: [], planungen: [] };
/** Rows and columns that the user added and that have no value yet, by planning and version. */
const added = new Map();
/** Only the answer to the latest request is shown. */
let turn = 0;

const address = (...parts) => "#" + parts.map(encodeURIComponent).join("/");

/** A form in place of the content. `fields` are label, name and what the browser may fill in. */
function card(title, button, fields, work) {
  turn += 1;
  $("titel").textContent = title;
  $("hinweis").textContent = "";
  $("aktionen").replaceChildren();
  const inputs = fields.map(([label, name, autocomplete]) =>
    el("label", {}, label, el("input", { name, autocomplete, required: true, type: name === "name" ? "text" : "password" })));
  const send = el("button", { textContent: button });
  const form = el("form", { className: "karte" }, ...inputs, send);
  form.addEventListener("submit", (e) => {
    e.preventDefault();
    attempt(async () => {
      send.disabled = true;
      try {
        await work(Object.fromEntries(new FormData(form)));
      } finally {
        send.disabled = false;
      }
    });
  });
  $("inhalt").replaceChildren(form);
  form.querySelector("input").focus();
}

function showLogin() {
  if (document.body.className === "anmeldung") return;
  document.body.className = "anmeldung";
  // The next person must not find what this one saw or typed.
  added.clear();
  card("Anmelden", "Anmelden", [["Name", "name", "username"], ["Passwort", "passwort", "current-password"]], async (values) => {
    await ask("/api/anmelden", values, true);
    document.body.className = "";
    await start();
  });
}

$("abmelden").addEventListener("click", () => attempt(async () => {
  await ask("/api/abmelden", {}, true);
  showLogin();
  say("Du bist abgemeldet.");
}));

$("passwort").addEventListener("click", () => {
  say("");
  const fields = [["Altes Passwort", "alt", "current-password"], ["Neues Passwort, mindestens 12 Zeichen", "neu", "new-password"], ["Neues Passwort noch einmal", "nochmal", "new-password"]];
  card("Passwort ändern", "Ändern", fields, async ({ alt, neu, nochmal }) => {
    if (neu !== nochmal) throw new Error("Die neuen Passwörter sind verschieden.");
    await ask("/api/passwort", { alt, neu }, true);
    await open();
    say("Das Passwort ist geändert.");
  });
});

async function start() {
  app = await ask("/api/app");
  $("konto").hidden = !app.nutzer;
  $("nutzer").textContent = app.nutzer ?? "";
  $("laden").hidden = !app.laden;
  document.title = app.name;
  $("projekt").textContent = app.name;
  const lines = [];
  if (app.letzter) lines.push(`Letzter Lauf: ${app.letzter[0]}, ${app.letzter[1]}`);
  if (app.naechster) lines.push(`Nächster Lauf: ${app.naechster}`);
  if (app.sicherung) lines.push(app.sicherung[1] ? `Sicherung fehlgeschlagen: ${app.sicherung[1]}` : `Letzte Sicherung: ${app.sicherung[0]}`);
  $("lauf").textContent = lines.join("\n");
  $("lauf").title = app.letzter?.[2] ?? "";
  const links = (names, kind) => names.map((n) => el("li", {}, el("a", { href: address(kind, n), textContent: n })));
  $("berichte").replaceChildren(...links(app.berichte, "bericht"));
  $("planungen").replaceChildren(...links(app.planungen.map((p) => p.name), "planung"));
  await open();
}

async function open() {
  const mine = ++turn;
  let [kind, name, version, draft] = location.hash.slice(1).split("/").map(decodeURIComponent);
  if (!name) [kind, name] = app.berichte.length ? ["bericht", app.berichte[0]] : ["planung", app.planungen[0]?.name];
  for (const a of document.querySelectorAll("nav a")) {
    if (a.getAttribute("href") === address(kind, name ?? "")) a.setAttribute("aria-current", "page");
    else a.removeAttribute("aria-current");
  }
  say("");
  $("titel").textContent = name ?? "Noch nichts da";
  $("hinweis").textContent = name ? "" : "Es gibt keine Berichte oder Planungen, die du sehen darfst.";
  $("aktionen").replaceChildren();
  $("inhalt").replaceChildren();
  if (!name) return;
  if (kind === "bericht") {
    const data = await ask("/api/bericht", { name });
    if (mine === turn) showReport(data);
  } else {
    const planning = app.planungen.find((p) => p.name === name);
    if (!planning) throw new Error(`Die Planung '${name}' gibt es nicht.`);
    const at = { name, version: version || planning.versionen[0], draft: draft === "entwurf", versions: planning.versionen, scenarios: planning.szenarien, copy: planning.uebernehmen, functions: planning.funktionen, typed: new Map() };
    const data = await ask("/api/planung", asked(at));
    if (mine === turn) showMask(at, data);
  }
}

/** Which version of a planning is asked for, and whether as the user's own draft. */
const asked = (at) => ({ name: at.name, version: at.version, ...(at.draft ? { entwurf: "ja" } : {}) });

const head = (text, props = {}) => el("th", { scope: "col", textContent: text, ...props });
const rowHead = (text) => el("th", { scope: "row", textContent: text });

/** Nodes of hierarchies that the user has folded, by page and by the names in their line. */
const folded = new Set();

/** Indent the lines of a hierarchy and add buttons that fold its nodes. `rows` are pairs of a line and its data, `at` is the column of the hierarchy. */
function foldable(rows, at) {
  if (at === null) return;
  const page = location.hash;
  const names = ([keys]) => keys.slice(0, at + 1).map((k) => (Array.isArray(k) ? k[0] : k));
  const id = (data) => JSON.stringify([page, ...names(data)]);
  const show = () => {
    // Below a folded node everything is hidden that is deeper than it.
    let below = Infinity;
    for (const { line, data, level, node } of all) {
      if (level <= below) below = Infinity;
      line.hidden = level > below;
      if (node && !line.hidden && folded.has(id(data))) below = level;
    }
  };
  const all = rows.map(([line, data]) => ({ line, data, level: data[3] ?? 0, node: data[4] === true }));
  all.forEach(({ line, data, level, node }, i) => {
    line.children[at].style.paddingLeft = `${28 + 18 * level}px`;
    const next = all.slice(i + 1).find((r) => id(r.data) !== id(data));
    // Of several lines for the same node only the first gets the button.
    if (!node || (i > 0 && id(all[i - 1].data) === id(data)) || !next || next.level <= level) return;
    const button = el("button", { type: "button", className: "falten" });
    const label = () => {
      const is = folded.has(id(data));
      button.textContent = is ? "▸" : "▾";
      button.ariaExpanded = String(!is);
      button.ariaLabel = `${names(data).at(-1)} ${is ? "aufklappen" : "zuklappen"}`;
    };
    button.addEventListener("click", () => {
      if (!folded.delete(id(data))) folded.add(id(data));
      label();
      show();
    });
    label();
    line.children[at].prepend(button);
  });
  show();
}

/** Keep the headings of the rows in sight, side by side, if they leave enough room for the values. */
function pin() {
  const table = $("inhalt").querySelector("table");
  const first = [...table.querySelectorAll("tbody tr:first-child > th")];
  let width = 0;
  const places = first.map((th) => (width += th.offsetWidth) - th.offsetWidth);
  if (width > $("inhalt").clientWidth / 2) return 0;
  for (const row of table.rows) {
    [...row.cells].slice(0, first.length).forEach((cell, i) => {
      cell.classList.add("fest");
      cell.style.left = `${places[i]}px`;
    });
  }
  return width;
}

function showReport(r) {
  $("hinweis").textContent = r.kennzahlen.join(", ") + (r.spalte ? ` nach ${r.spalte}` : "");
  if (!r.daten.length) return say("Der Bericht hat noch keine Daten.");
  const single = r.kennzahlen.length === 1;
  const top = el("tr", {}, ...r.zeilen.map((z) => head(z, { className: "links" })));
  for (const shown of r.werte) {
    for (const k of r.kennzahlen) top.append(head(!r.spalte ? k : single ? shown : `${shown} ${k}`));
  }
  const lines = r.daten.map(([keys, cells, sum, , node]) =>
    el("tr", { className: sum || node ? "summe" : "" }, ...keys.map(rowHead), ...cells.map((c) => el("td", { textContent: c }))));
  $("inhalt").replaceChildren(el("table", {}, el("thead", {}, top), el("tbody", {}, ...lines)));
  pin();
  foldable(r.daten.map((d, i) => [lines[i], d]), r.hierarchie);
}

const EMPTY = ["", ""];
/** In place of a value: the sum over all of them. */
const ALL = ["Summe", { alle: true }];
/** Whether a field is a sum: over everything, or below a node of a hierarchy. */
const isSum = (key) => key.some(([, v]) => v?.alle || v?.knoten !== undefined);
const same = (a, b) => JSON.stringify(a.map((v) => v[1])) === JSON.stringify(b.map((v) => v[1]));

/** Add to the answer of the server what the user added and nobody has filled yet. */
function withAdded(at, m) {
  const id = address(at.name, at.version, ...(at.draft ? ["entwurf"] : []));
  if (!added.has(id)) added.set(id, { rows: [], columns: [] });
  const mine = added.get(id);
  mine.columns = mine.columns.filter((c) => !m.werte.some((w) => same([w], [c])));
  mine.rows = mine.rows.filter((r) => !m.daten.some(([keys]) => same(keys, r)));
  const more = mine.columns.map(() => EMPTY);
  m.werte.push(...mine.columns);
  m.summen.push(...more);
  for (const line of m.daten) line[1].push(...more);
  for (const r of mine.rows) m.daten.push([r, m.werte.map(() => EMPTY), EMPTY]);
  return mine;
}

/** The functions of a planning, each with its inputs. What was typed stays when the form is shown anew. */
function functionList(at) {
  const box = el("details", { className: "funktionen", open: at.open === true }, el("summary", { textContent: "Funktionen" }));
  box.addEventListener("toggle", () => { at.open = box.open; });
  for (const [name, label, inputs] of at.functions) {
    const fields = inputs.map(([title, preset], i) => {
      const id = `${name}/${i}`;
      const input = el("input", { value: at.typed.get(id) ?? preset, required: true, autocomplete: "off" });
      input.addEventListener("input", () => at.typed.set(id, input.value));
      return el("label", {}, `${title} `, input);
    });
    const form = el("form", {}, el("strong", { textContent: label }), ...fields, el("button", { textContent: "Ausführen" }));
    form.addEventListener("submit", (e) => {
      e.preventDefault();
      const values = fields.map((f) => ["eingabe", f.querySelector("input").value]);
      change(at, "/api/funktion", [["funktion", name], ...values]);
    });
    box.append(form);
  }
  return box;
}

function showMask(at, m) {
  const empty = m.daten.every(([, cells]) => cells.every(([, plan]) => /^[0,]*$/.test(plan)));
  const mine = withAdded(at, m);
  at.stand = m.stand;
  const again = () => attempt(async () => showMask(at, await ask("/api/planung", asked(at))));
  $("hinweis").textContent = `${m.kennzahl}. Im Feld steht der Plan, darunter das Ist. Eine neue Summe wird auf die Werte verteilt.${at.draft ? " Das ist dein Entwurf. Andere sehen ihn erst, wenn du ihn veröffentlichst." : ""}`;

  const go = (version, draft) => { location.hash = address("planung", at.name, version, ...(draft ? ["entwurf"] : [])); };
  const version = el("select", {}, ...at.versions.map((v) => el("option", { value: v, textContent: at.scenarios[v] ? `${v} (baut auf ${at.scenarios[v]} auf)` : v, selected: v === at.version })));
  version.addEventListener("change", () => { go(version.value, at.draft); });
  const draft = el("input", { type: "checkbox", checked: at.draft });
  draft.addEventListener("change", () => go(at.version, draft.checked));
  const adder = (label, names, add) => {
    const fields = names.map((n) => el("input", { required: true, placeholder: n, ariaLabel: n }));
    const form = el("form", {}, ...fields, el("button", { textContent: label }));
    form.addEventListener("submit", (e) => {
      e.preventDefault();
      add(fields.map((f) => [f.value.trim(), f.value.trim()]));
      again();
    });
    return form;
  };
  const actions = [el("label", {}, "Version ", version), el("label", { title: "Deine Änderungen siehst nur du, bis du sie veröffentlichst" }, draft, " Entwurf")];
  if (at.draft && m.daten.some(([, cells]) => cells.some((c) => c[2]))) {
    const publish = el("button", { type: "button", textContent: "Veröffentlichen", title: "Alle sehen dann deine Änderungen" });
    publish.addEventListener("click", () => change(at, "/api/veroeffentlichen", {}));
    const discard = el("button", { type: "button", textContent: "Entwurf verwerfen" });
    discard.addEventListener("click", () => change(at, "/api/verwerfen", {}));
    actions.push(publish, discard);
  }
  actions.push(adder("Zeile hinzufügen", m.zeilen, (key) => mine.rows.push(key)));
  if (m.spalte && !m.vollstaendig) actions.push(adder("Spalte hinzufügen", [m.spalte], (key) => mine.columns.push(key[0])));
  if (m.rueckgaengig) {
    const undo = el("button", { type: "button", textContent: "Rückgängig", title: "Nimmt deine letzte Eingabe zurück" });
    undo.addEventListener("click", () => change(at, "/api/rueckgaengig", {}));
    actions.push(undo);
  }
  if (m.sperren) {
    const lock = el("button", { type: "button", textContent: m.gesperrt ? "Version entsperren" : "Version sperren" });
    lock.addEventListener("click", () => change(at, "/api/sperren", { sperren: m.gesperrt ? "nein" : "ja" }));
    actions.push(lock);
  } else if (m.gesperrt) {
    actions.push(el("span", { textContent: "Diese Version ist gesperrt." }));
  }
  if (at.copy && !m.gesperrt && !m.spalten_gesperrt.includes(true) && empty && m.summen.some(([actual], column) => actual && !m.spalten_fest[column])) {
    const copy = el("button", { type: "button", textContent: "Ist-Werte übernehmen" });
    copy.addEventListener("click", () => change(at, "/api/uebernehmen", {}));
    actions.push(copy);
  }
  if (at.functions.length && !m.gesperrt) actions.push(functionList(at));
  $("aktionen").replaceChildren(...actions);

  const field = ([actual, plan, drafted], key, row, column) => {
    const input = el("input", { value: plan, inputMode: "decimal", autocomplete: "off" });
    input.ariaLabel = `Plan ${key.map((k) => k[0]).join(", ")}`;
    input.dataset.at = `${row}/${column}`;
    input.dataset.key = JSON.stringify(key.map((k) => k[1]));
    input.disabled = m.gesperrt || m.spalten_gesperrt[column] === true || m.spalten_fest[column] === true;
    input.seen = plan;
    input.sent = plan;
    // A field that was filled again after an answer sends no "change", so leaving it counts too.
    for (const event of ["change", "blur"]) input.addEventListener(event, () => save(at, key, input));
    const className = isSum(key) ? "plan summe" : drafted ? "plan entwurf" : "plan";
    return el("td", { className }, input, el("span", { className: "ist", textContent: actual }));
  };
  const top = el("tr", {}, ...m.zeilen.map((z) => head(z, { className: "links" })));
  m.werte.forEach(([shown, value], column) => {
    const th = head(m.spalte ? shown : m.kennzahl);
    top.append(th);
    const locked = m.spalten_gesperrt[column] === true;
    if (!m.spalte || m.gesperrt || m.spalten_fest[column] || !(m.sperren || locked)) return;
    const lock = el("button", { type: "button", className: locked ? "schloss zu" : "schloss", textContent: locked ? "gesperrt" : "offen", disabled: !m.sperren });
    lock.ariaLabel = `${shown} ${locked ? "entsperren" : "sperren"}`;
    lock.title = lock.ariaLabel;
    const which = value === null ? { leer: "" } : { merkmal: value };
    lock.addEventListener("click", () => change(at, "/api/sperren", { sperren: locked ? "nein" : "ja", ...which }));
    th.append(lock);
  });
  if (m.spalte) top.append(head("Summe"));
  const lines = m.daten.map(([keys, cells, total, , node], row) => {
    const line = el("tr", {}, ...keys.map(([shown]) => rowHead(shown)));
    if (node) line.className = "summe";
    cells.forEach((cell, column) => {
      line.append(field(cell, m.spalte ? [...keys, m.werte[column]] : keys, row, column));
    });
    if (m.spalte) line.append(field(total, [...keys, ALL], row, cells.length));
    return line;
  });
  foldable(m.daten.map((d, i) => [lines[i], d]), m.hierarchie);
  const bottom = el("tr", {}, ...m.zeilen.map((_, i) => el("th", { className: "summe links", textContent: i ? "" : "Summe" })));
  const every = m.zeilen.map(() => ALL);
  m.summen.forEach((cell, column) => bottom.append(field(cell, m.spalte ? [...every, m.werte[column]] : every, m.daten.length, column)));
  if (m.spalte) bottom.append(field(m.gesamt, [...every, ALL], m.daten.length, m.summen.length));

  // The table is new, but the user is still in the same place of it, perhaps while typing.
  const old = document.activeElement?.dataset?.key ? document.activeElement : null;
  const typed = old && old.value !== old.sent ? old.value : null;
  const scrolled = [$("inhalt").scrollLeft, $("inhalt").scrollTop];
  replacing = true;
  $("inhalt").replaceChildren(el("table", {}, el("thead", {}, top), el("tbody", {}, ...lines, bottom)));
  replacing = false;
  const pinned = pin();
  // Whoever opens the form begins where something can be entered.
  const open = m.spalte ? m.spalten_fest.indexOf(false) : -1;
  if (!at.shown && open > 0) scrolled[0] = top.cells[m.zeilen.length + open].offsetLeft - top.cells[0].offsetLeft - pinned;
  at.shown = true;
  [$("inhalt").scrollLeft, $("inhalt").scrollTop] = scrolled;
  const input = old && [...document.querySelectorAll("input[data-key]")].find((i) => i.dataset.key === old.dataset.key);
  if (!input) return;
  input.focus({ preventScroll: true });
  if (typed === null) input.select();
  else input.value = typed;
}

/** Something else than an entry that changes the planning. It waits for the entries before it. */
function change(at, path, values) {
  const mine = turn;
  queue = queue.then(() => attempt(async () => {
    try {
      const { meldung, maske } = await ask(path, [...Object.entries(asked(at)), ...(at.draft ? [["stand", at.stand]] : []), ...(Array.isArray(values) ? values : Object.entries(values))], true);
      if (mine !== turn) return;
      showMask(at, maske);
      say(meldung);
    } catch (e) {
      if (e.status === 409 && mine === turn) showMask(at, await ask("/api/planung", asked(at)));
      throw e;
    }
  }));
}

/** Entries are saved one after the other, in the order in which they were made. */
let queue = Promise.resolve();
let waiting = 0;
let failures = [];
let replacing = false;

function save(at, key, input) {
  const entry = input.value.trim();
  if (replacing || entry === input.sent) return;
  input.sent = entry;
  const mine = turn;
  waiting += 1;
  say("Speichert …");
  queue = queue.then(() => attempt(async () => {
    const values = [...Object.entries(asked(at)), ["gesehen", input.seen], ["neu", entry]];
    for (const [, v] of key) values.push(v === null ? ["leer", ""] : v.alle ? ["alle", ""] : v.knoten !== undefined ? ["knoten", v.knoten] : ["merkmal", v]);
    let mask = null;
    let done = "";
    try {
      ({ meldung: done, maske: mask } = await ask("/api/planung", values, true));
      input.seen = entry;
      input.removeAttribute("aria-invalid");
    } catch (e) {
      if (!e.status) throw e;
      input.setAttribute("aria-invalid", "true");
      failures.push(`${key.map((k) => k[0]).join(", ")}: ${e.message}`);
      if (e.status === 409) mask = await ask("/api/planung", asked(at));
    } finally {
      waiting -= 1;
    }
    // While more entries wait, a new table would wipe them out.
    if (waiting > 0) return;
    if (mask && mine === turn) showMask(at, mask);
    if (failures.length) say(failures.join("\n"), true);
    else say(done);
    failures = [];
  }));
}

$("inhalt").addEventListener("keydown", (e) => {
  const at = e.target.dataset?.at;
  if (e.key !== "Enter" || !at) return;
  e.preventDefault();
  const [row, column] = at.split("/").map(Number);
  const step = e.shiftKey ? -1 : 1;
  const field = (row) => document.querySelector(`input[data-at="${row}/${column}"]`);
  let to = row + step;
  while (field(to)?.closest("tr").hidden) to += step;
  const next = field(to);
  // Leaving the field saves it.
  if (next) next.focus();
  else e.target.blur();
  next?.select();
});

$("laden").addEventListener("click", () => attempt(async () => {
  $("laden").disabled = true;
  say("Lädt …");
  let run;
  try {
    run = await ask("/api/ausfuehren", {}, true);
  } catch (e) {
    await start();
    throw e;
  } finally {
    $("laden").disabled = false;
  }
  await start();
  say(["Modell und Daten sind geladen.", ...run.hinweise].join("\n"));
}));

addEventListener("hashchange", () => attempt(open));
attempt(start);
