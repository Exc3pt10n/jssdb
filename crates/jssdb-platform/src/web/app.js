"use strict";

const $ = (id) => document.getElementById(id);

/** An element with properties and children. Text never becomes HTML. */
function el(tag, props = {}, ...children) {
  const e = Object.assign(document.createElement(tag), props);
  e.append(...children);
  return e;
}

function say(text, failed = false) {
  // Messages of the server go on behind a file and line in the terminal, so they begin small.
  $("meldung").textContent = text.replace(/^[a-zäöü]+(?= )/, (word) => word[0].toUpperCase() + word.slice(1));
  $("meldung").className = failed ? "fehler" : "";
}

/** With a file the values go into the address. */
async function ask(path, values, post = false, file = null) {
  const body = new URLSearchParams(values);
  const answer = post
    ? await fetch(file !== null ? `${path}?${body}` : path, { method: "POST", body: file ?? body, headers: { "X-JSSDB": "1" } })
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

let app = { uebersichten: [], ansichten: [], berichte: [], planungen: [] };
/** Rows and columns that the user added and that have no value yet, by planning and version. */
const added = new Map();
/** Only the answer to the latest request is shown. */
let turn = 0;
/** What `app` says about the open page. */
let page = null;
/** What the open page shows, each with the `kind` and `name` to ask for, the `state` it shows, and how to `refresh` it. */
let parts = [];

/** Remember an answer as what `part` shows. Whether it says anything new. */
function renewed(part, { zustand, ...rest }) {
  const text = JSON.stringify(rest);
  const is = text !== part.text;
  Object.assign(part, { state: zustand, text });
  return is;
}

const address = (...parts) => "#" + parts.map(encodeURIComponent).join("/");

/** A form in place of the content. `fields` are label, name and what the browser may fill in. */
function card(title, button, fields, work) {
  turn += 1;
  page = null;
  parts = [];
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
  $("kommentare").replaceChildren();
  $("inhalt").replaceChildren(form);
  form.querySelector("input").focus();
}

/** With `again` the provider of the company asks for the password in any case, because another person may sit here now. */
function showLogin(again = false) {
  if (document.body.className === "anmeldung") return;
  document.body.className = "anmeldung";
  // The next person must not find what this one saw or typed. Around the page it is only hidden.
  added.clear();
  openedViews.clear();
  for (const id of ["uebersichten", "ansichten", "berichte", "planungen", "lauf", "nutzer"]) $(id).replaceChildren();
  $("lauf").title = "";
  card("Anmelden", "Anmelden", [["Name", "name", "username"], ["Passwort", "passwort", "current-password"]], async (values) => {
    await ask("/api/anmelden", values, true);
    document.body.className = "";
    await start();
  });
  const form = document.querySelector("form.karte");
  attempt(async () => {
    const { knopf } = await ask("/api/anmeldung");
    if (!knopf || !form.isConnected) return;
    const link = el("a", { href: `/anmeldung/firma${again ? "?neu=ja" : ""}`, textContent: knopf, className: "firma" });
    // The way back leads to the beginning, so remember the open page.
    link.addEventListener("click", () => sessionStorage.setItem("jssdb_seite", location.hash));
    form.before(link);
  });
}

$("abmelden").addEventListener("click", () => attempt(async () => {
  await ask("/api/abmelden", {}, true);
  showLogin(true);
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
  const before = sessionStorage.getItem("jssdb_seite");
  sessionStorage.removeItem("jssdb_seite");
  if (before && !location.hash) history.replaceState(null, "", before);
  showApp();
  await open();
}

/** Everything around the page. */
function showApp() {
  document.documentElement.dataset.farben = app.farben;
  $("konto").hidden = !app.nutzer;
  $("passwort").hidden = app.firma;
  $("nutzer").textContent = app.nutzer ?? "";
  $("laden").hidden = !app.laden;
  $("zum_protokoll").hidden = !app.protokoll;
  $("zur_freigabe").hidden = !app.freigabe;
  $("zu_laeufen").hidden = !app.laden;
  $("zum_hochladen").hidden = !app.hochladen;
  $("zur_verwaltung").hidden = !(app.protokoll && app.nutzer);
  $("neuer").hidden = !app.neuer;
  if (app.neuer) Object.assign($("neuer").firstChild, { textContent: `JSSDB ${app.neuer[0]} ist da`, href: app.neuer[1] });
  $("projekt").textContent = app.name;
  const lines = [];
  if (app.letzter) lines.push(`Letzter Lauf: ${app.letzter[0]}, ${app.letzter[1]}`);
  if (app.naechster) lines.push(`Nächster Lauf: ${app.naechster}`);
  if (app.neue_zeilen) {
    const [seconds, last] = app.neue_zeilen;
    lines.push(`Neue Zeilen: alle ${seconds} Sekunden${last ? `, ${last[1] === "Fehler" ? `Fehler seit ${last[0]}` : `zuletzt ${last[0]}`}` : ""}`);
  }
  if (app.sicherung) lines.push(app.sicherung[1] ? `Sicherung fehlgeschlagen: ${app.sicherung[1]}` : `Letzte Sicherung: ${app.sicherung[0]}`);
  $("lauf").textContent = lines.join("\n");
  $("lauf").title = [app.letzter?.[2], app.neue_zeilen?.[1]?.[2]].filter(Boolean).join("\n");
  /** What belongs to an area stands below its name, behind everything that is shared. */
  const links = (names, kind) => {
    const groups = new Map([["", []]]);
    for (const [n, title] of names) {
      const area = app.bereiche[`${kind}/${n}`] ?? "";
      if (!groups.has(area)) groups.set(area, []);
      groups.get(area).push(el("li", {}, el("a", { href: address(kind, n), textContent: title })));
    }
    const sorted = [...groups].sort(([a], [b]) => a.localeCompare(b, "de"));
    return sorted.flatMap(([area, items]) => (area ? [el("li", { className: "bereich", textContent: area }), ...items] : items));
  };
  for (const kind of ["uebersichten", "ansichten", "berichte", "planungen"]) $(`kopf_${kind}`).hidden = !app[kind].length;
  $("uebersichten").replaceChildren(...links(app.uebersichten, "uebersicht"));
  const titles = { bericht: app.berichte, uebersicht: app.uebersichten };
  $("ansichten").replaceChildren(...app.ansichten.map((v) => el("li", {}, el("a", { href: viewAddress(v), textContent: v[2], title: titles[v[0]].find(([n]) => n === v[1])?.[1] ?? v[1] }))));
  $("berichte").replaceChildren(...links(app.berichte, "bericht"));
  $("planungen").replaceChildren(...links(app.planungen.map((p) => [p.name, p.titel]), "planung"));
  mark();
}

/** Which page the address names, and what `app` says about it. */
function place() {
  const plain = (part) => {
    try {
      return decodeURIComponent(part);
    } catch {
      // A damaged address. As it stands it names no page, and everything else goes on.
      return part;
    }
  };
  let [kind, name, ...more] = location.hash.slice(1).split("/").map(plain);
  if (!name) [kind, name] = app.uebersichten.length ? ["uebersicht", app.uebersichten[0][0]] : app.berichte.length ? ["bericht", app.berichte[0][0]] : ["planung", app.planungen[0]?.name];
  const entry = kind === "planung" ? app.planungen.find((p) => p.name === name) : app[kind === "bericht" ? "berichte" : "uebersichten"].find(([n]) => n === name);
  return { kind, name, more, entry };
}

/** Mark the open page among the links. */
function mark() {
  const { kind, name, more } = place();
  const own = app.ansichten.find((v) => v[0] === kind && v[1] === name && new URLSearchParams(v[3]).toString() === new URLSearchParams(more[0]).toString());
  const open = own ? viewAddress(own) : address(kind, kind === "verwaltung" ? "zustand" : name ?? "");
  for (const a of document.querySelectorAll("nav a")) {
    if (a.getAttribute("href") === open) a.setAttribute("aria-current", "page");
    else a.removeAttribute("aria-current");
  }
}

/** On a small screen the links are only there when asked for. */
function menu(open) {
  document.querySelector("nav").classList.toggle("offen", open);
  $("menue").ariaExpanded = String(open);
}
$("menue").addEventListener("click", () => menu($("menue").ariaExpanded !== "true"));
document.querySelector("nav").addEventListener("keydown", (e) => {
  if (e.key !== "Escape" || $("menue").ariaExpanded !== "true") return;
  menu(false);
  $("menue").focus();
});
// The address of the open page leads nowhere new, but the reader wants to see it.
$("ziele").addEventListener("click", (e) => { if (e.target.closest("a")) menu(false); });
$("zum_inhalt").addEventListener("click", () => document.querySelector("main").focus());

/** What stands in place of a page that cannot be shown. */
function instead(e) {
  if (e.status === 401 || document.body.className === "anmeldung") return;
  const { kind, name, more: [chosen], entry } = place();
  if (kind === "bericht" && entry && chosen) {
    // The model has changed since somebody chose this, or a day is missing. The report itself is there.
    $("aktionen").replaceChildren(keeper(kind, name, new URLSearchParams(chosen)));
    return $("inhalt").replaceChildren(el("p", {}, el("a", { href: address(kind, name), textContent: "Zurück zum Bericht wie im Modell" })));
  }
  const first = [...document.querySelectorAll("#ziele li a")].find((a) => !a.hasAttribute("aria-current"));
  $("inhalt").replaceChildren(...(first ? [el("p", {}, "Weiter zu ", el("a", { href: first.getAttribute("href"), textContent: first.textContent }), " oder einer anderen Seite im Menü.")] : []));
}

async function open() {
  const mine = turn + 1;
  try {
    await openPage();
  } catch (e) {
    if (mine === turn) instead(e);
    throw e;
  }
}

async function openPage() {
  const mine = ++turn;
  const { kind, name, more: [version, draft], entry } = place();
  page = JSON.stringify(entry ?? "");
  parts = [];
  mark();
  say("");
  const title = kind === "verwaltung" ? "Verwaltung" : kind === "protokoll" ? "Protokoll" : kind === "freigabe" ? "Freigabe für den nächsten Server" : kind === "hochladen" ? "Dateien hochladen" : kind === "laeufe" ? (name === "alle" ? "Ladeläufe" : `Ladeläufe: ${name}`) : kind === "planung" ? entry?.titel : entry?.[1];
  $("titel").textContent = title ?? name ?? "Noch nichts da";
  document.title = title ? `${title} · ${app.name}` : app.name;
  menu(false);
  // Most answers come at once, and a flicker helps nobody.
  const waits = el("p", { className: "leise", textContent: "Wird geladen …" });
  setTimeout(() => { if (mine === turn && !$("inhalt").firstChild && !$("meldung").textContent) $("inhalt").append(waits); }, 300);
  $("hinweis").title = "";
  $("hinweis").textContent = name ? "" : "Es gibt keine Berichte oder Planungen, die du sehen darfst.";
  $("aktionen").replaceChildren();
  $("inhalt").replaceChildren();
  $("kommentare").replaceChildren();
  if (!name) return;
  if (kind === "laeufe") {
    await showRuns(name === "alle" ? "" : name, mine);
  } else if (kind === "hochladen") {
    await showUploads(mine);
  } else if (kind === "freigabe") {
    await showRelease(name === "alles" ? "" : name, mine);
  } else if (kind === "verwaltung") {
    await showAdmin(name, mine, version);
  } else if (kind === "protokoll") {
    await showProtocol(name, mine);
  } else if (kind === "uebersicht") {
    if (!entry) throw new Error(`Die Übersicht '${name}' gibt es nicht.`);
    showOverview(entry, new URLSearchParams(version ?? ""));
  } else if (kind === "bericht") {
    // Behind the name stands what the reader chose, as it is sent.
    const chosen = new URLSearchParams(version ?? "");
    const data = await ask("/api/bericht", [["name", name], ...chosen]);
    if (mine === turn) showReport(name, chosen, data);
  } else {
    if (!entry) throw new Error(`Die Planung '${name}' gibt es nicht.`);
    const at = { name, version: version || entry.versionen[0], draft: draft === "entwurf", typed: new Map() };
    at.part = {
      kind, name, box: $("inhalt"),
      // The page stays, so what the model says about the planning is taken over here.
      take: (p) => Object.assign(at, { versions: p.versionen, scenarios: p.szenarien, change: p.aendern, copy: p.uebernehmen, functions: p.funktionen, forecast: p.prognose === true }),
      refresh: () => refreshMask(at, mine),
    };
    at.part.take(entry);
    const data = await ask("/api/planung", asked(at));
    if (mine !== turn) return;
    parts = [at.part];
    showMask(at, data);
  }
}

/** Which version of a planning is asked for, and whether as the user's own draft. */
const asked = (at) => ({ name: at.name, version: at.version, ...(at.draft ? { entwurf: "ja" } : {}) });

const head = (text, props = {}) => el("th", { scope: "col", textContent: text, ...props });
const rowHead = (text) => el("th", { scope: "row", textContent: text });

/** Nodes of hierarchies that the user has folded, or lines of structures that they have unfolded, by page and by the names in their line. */
const folded = new Set();

/** Indent the lines of a hierarchy and add buttons that fold its nodes. `rows` are pairs of a line and its data, `at` is the column of the hierarchy. */
function foldable(rows, at, closed = false) {
  if (at === null) return;
  // Without filters and version, so what is folded stays so when they change.
  const page = location.hash.split("/", 2).join("/");
  const names = ([keys]) => keys.slice(0, at + 1).map((k) => (Array.isArray(k) ? k[0] : k));
  const id = (data) => JSON.stringify([page, ...names(data)]);
  const show = () => {
    // Below a folded node everything is hidden that is deeper than it.
    let below = Infinity;
    for (const { line, data, level, node } of all) {
      if (level <= below) below = Infinity;
      line.hidden = level > below;
      if (node && !line.hidden && folded.has(id(data)) !== closed) below = level;
    }
  };
  const all = rows.map(([line, data]) => ({ line, data, level: data[3] ?? 0, node: closed || data[4] === true }));
  all.forEach(({ line, data, level, node }, i) => {
    line.children[at].style.paddingLeft = `${28 + 18 * level}px`;
    const next = all.slice(i + 1).find((r) => id(r.data) !== id(data));
    // Of several lines for the same node only the first gets the button.
    if (!node || (i > 0 && id(all[i - 1].data) === id(data)) || !next || next.level <= level) return;
    const button = el("button", { type: "button", className: "falten" });
    const label = () => {
      const is = folded.has(id(data)) !== closed;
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

/** Keep the headings of the rows in sight, side by side. If they need more than half of the room, the longest are cut off. */
function pin(box) {
  const table = box.querySelector("table");
  const first = [...table.querySelectorAll("tbody tr:first-child > th")];
  const most = box.clientWidth / 2;
  const all = [...table.rows].map((row) => [...row.cells].slice(0, first.length));
  const wide = first.map((th) => th.offsetWidth);
  if (wide.reduce((a, b) => a + b, 0) > most) {
    // The largest width that all can have.
    let [left, cap] = [most, 0];
    [...wide].sort((a, b) => a - b).forEach((w, i) => {
      cap = Math.max(cap, left / (wide.length - i));
      left -= Math.min(w, cap);
    });
    if (cap < 70) return 0;
    for (const cells of all) {
      cells.forEach((cell, i) => {
        if (wide[i] <= cap) return;
        cell.classList.add("knapp");
        cell.style.maxWidth = `${Math.floor(cap)}px`;
        cell.title = cell.textContent;
      });
    }
  }
  let width = 0;
  const places = first.map((th) => (width += th.offsetWidth) - th.offsetWidth);
  for (const cells of all) {
    cells.forEach((cell, i) => {
      cell.classList.add("fest");
      cell.style.left = `${places[i]}px`;
    });
  }
  return width;
}

/** What a reader chose for a report: `[["zeile", …], …, ["filter", …], ["wert", …], …]` taken apart. */
/** What says how a filter limits its `Merkmal`. */
const LIMITS = ["wert", "ausser", "von", "bis", "zeitraum", "vor", "letzte"];

function choiceOf(chosen) {
  const filters = new Map();
  let last = null;
  for (const [n, v] of chosen) {
    if (n === "filter") {
      // A second one for the same, as from a tile and its page, holds as well.
      last = filters.get(v);
      if (last) last.push([n, v]);
      else filters.set(v, (last = []));
    } else if (LIMITS.includes(n)) last?.push([n, v]);
  }
  const order = [...chosen].filter(([n]) => ["sortiert", "sortspalte", "richtung", "hoechstens", "in"].includes(n));
  return { kind: chosen.get("diagramm"), day: chosen.get("stichtag"), order, layout: [...chosen].filter(([n]) => n === "zeile" || n === "spalte"), filters };
}

/** A field for the day that is looked at. Without a day it is today again. */
function dayField(day, go) {
  const field = el("input", { type: "date", value: day, min: "1900-01-01", max: "9999-12-31" });
  // "0002" is a year on the way to 2026, and less than `min`.
  let waits, taken = false;
  const take = () => {
    clearTimeout(waits);
    if (taken || field.value === day || !field.checkValidity()) return;
    taken = true;
    go(field.value);
  };
  field.addEventListener("blur", take);
  field.addEventListener("keydown", (e) => { if (e.key === "Enter") take(); });
  // A day chosen in the calendar holds at once, but somebody who types may still go on with the month.
  field.addEventListener("change", () => { clearTimeout(waits); waits = setTimeout(take, 900); });
  return el("label", { className: "tag" }, "Stichtag", field);
}

/** A button that saves an answer of the server as a file. */
function saver(label, path, values, file, failed = () => {}) {
  const button = el("button", { type: "button", textContent: label });
  button.addEventListener("click", () => attempt(async () => {
    const answer = await fetch(`${path}?${new URLSearchParams(values)}`);
    if (!answer.ok) {
      failed();
      throw new Error((await answer.json()).fehler);
    }
    const link = el("a", { href: URL.createObjectURL(await answer.blob()), download: file });
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 60_000);
  }));
  return button;
}

const STEPS = {
  eingereicht: ["Zur Freigabe einreichen", "eingereicht"],
  zurueckgezogen: ["Zurückziehen", "zurückgezogen"],
  freigegeben: ["Freigeben", "freigegeben"],
  zurueckgegeben: ["Zurückgeben", "zurückgegeben"],
};

/** Where a version stands on its way to approval, and the steps that this user can take. */
function approval(at, { moeglich, verlauf }) {
  const line = ([step, text, user, time]) => `${time}: ${STEPS[step]?.[1] ?? step} von ${user}${text ? `: ${text}` : ""}`;
  const box = el("div", { className: "freigabe" }, el("strong", { textContent: verlauf.length ? `Stand: ${line(verlauf.at(-1))}` : "Noch nicht zur Freigabe eingereicht" }));
  if (moeglich.length) {
    const note = el("input", { placeholder: "Bemerkung", ariaLabel: "Bemerkung zur Freigabe", maxLength: 1000 });
    const buttons = moeglich.map((schritt) => {
      const button = el("button", { type: "button", textContent: STEPS[schritt][0] });
      button.addEventListener("click", () => change(at, "/api/freigabe", { schritt, bemerkung: note.value }));
      return button;
    });
    box.append(el("div", {}, note, ...buttons));
  }
  if (verlauf.length > 1) box.append(el("details", {}, el("summary", { textContent: "Verlauf" }), ...verlauf.map((v) => el("p", { textContent: line(v) }))));
  return box;
}

/** What was said about a value, with a field to add something. It stays while the user goes there from the value. */
function showComments(at, key, about) {
  const box = $("kommentare");
  const same = box.of && JSON.stringify(box.of) === JSON.stringify(key);
  const typed = same && !box.sent ? box.querySelector("input")?.value ?? "" : "";
  Object.assign(box, { of: key, sent: false });
  const field = el("input", { required: true, placeholder: "Kommentar", ariaLabel: "Neuer Kommentar", maxLength: 1000, value: typed });
  const form = el("form", {}, field, el("button", { textContent: "Kommentieren" }));
  form.addEventListener("submit", (e) => {
    e.preventDefault();
    box.sent = true;
    change(at, "/api/kommentar", [...key.map(([, value]) => (value === null ? ["leer", ""] : ["merkmal", value])), ["text", field.value]]);
  });
  box.replaceChildren(el("strong", { textContent: `Kommentare zu ${key.map((k) => k[0]).join(", ")}` }),
    ...about.map(([, text, user, time]) => el("p", {}, `${text} `, el("span", { className: "leise", textContent: `${user}, ${time}` }))), form);
}

/** Open a report with a filter for each of `keys`, pairs of a Merkmal and its value as the report shows them. `given` is what is chosen already. */
async function drill(name, given, r, keys) {
  const chosen = new URLSearchParams(given);
  const { filters } = choiceOf(chosen);
  const day = chosen.get("stichtag");
  await Promise.all(keys.map(async ([label, shown]) => {
    const [of, , , filter] = r.merkmale.find((m) => m[1] === label) ?? [];
    // The days of a course are no Merkmal. Such a day becomes the one that is looked at.
    if (of === "stichtag" && r.stichtag) return chosen.set("stichtag", shown);
    if (!filter) return;
    const { werte } = await ask("/api/werte", { name, merkmal: of, ...(day ? { stichtag: day } : {}) });
    const value = werte.find((w) => w[1].trim() === shown)?.[0];
    if (value !== undefined) filters.set(of, [["wert", value]]);
  }));
  const all = [...[...chosen].filter(([n]) => n !== "filter" && !LIMITS.includes(n)), ...sent(filters)];
  location.hash = address("bericht", name, ...(all.length ? [new URLSearchParams(all).toString()] : []));
}
/** What a chart does with the mark that somebody clicks. */
const drills = (name, given, r) => (keys) => {
  const mine = turn;
  attempt(async () => { if (mine === turn) await drill(name, given, r, keys); });
};

/** Fields to lay out and filter a report, and buttons to take it along. */
function reportActions(name, chosen, r) {
  const { kind, day, layout, filters, order } = choiceOf(chosen);
  const go = (layout, shown = kind, sort = order, on = day) => {
    const all = [...(shown ? [["diagramm", shown]] : []), ...(on ? [["stichtag", on]] : []), ...layout, ...sort, ...sent(filters)];
    location.hash = address("bericht", name, ...(all.length ? [new URLSearchParams(all).toString()] : []));
  };
  const box = el("details", { className: "aufriss", open: layout.length > 0 || filters.size > 0 || order.length > 0 }, el("summary", { textContent: "Aufteilen, filtern und sortieren" }));
  const place = (of, to) => {
    const rows = r.merkmale.filter((m) => typeof m[2] === "number" && m[0] !== of).sort((a, b) => a[2] - b[2]).map((m) => m[0]);
    const column = r.merkmale.find((m) => m[2] === "spalte" && m[0] !== of)?.[0] ?? "";
    // Whoever adds a row wants to look into the ones that are there.
    if (to === "zeile") rows.push(of);
    go([...rows.map((m) => ["zeile", m]), ["spalte", to === "spalte" ? of : column]]);
  };
  for (const [of, label, at, filter, periods] of r.merkmale) {
    const now = typeof at === "number" ? "zeile" : at ?? "";
    // The days of a course are no Merkmal, so they only go across.
    const choices = [["", "nicht gezeigt"], ...(of === "stichtag" ? [] : [["zeile", "in Zeilen"]]), ["spalte", "in Spalten"]];
    const select = el("select", { ariaLabel: `${label} zeigen` }, ...choices.map(([value, textContent]) => el("option", { value, textContent, selected: value === now })));
    select.addEventListener("change", () => place(of, select.value));
    const line = el("div", { className: "merkmal" }, el("strong", { textContent: label }), select);
    if (filter) line.append(filterBox([name], of, label, filter, periods, filters, day, () => go(layout)));
    box.append(line);
  }
  const unit = order.filter(([n]) => n === "in");
  if (r.namen.length) {
    const [by, way = "absteigend", most = null, column] = r.sortierung ?? [];
    const now = r.namen.findIndex(([n, c]) => n === by && c === column);
    const select = (label, choices, now) => el("select", { ariaLabel: label }, ...choices.map(([value, textContent]) => el("option", { value, textContent, selected: value === now })));
    const field = select("Sortieren nach", [["", "wie die Merkmale"], ...r.namen.map(([, , shown], i) => [i, shown])], now < 0 ? "" : now);
    const direction = select("Richtung", [["absteigend", "größte zuerst"], ["aufsteigend", "kleinste zuerst"]], way);
    const limit = el("input", { type: "number", min: 1, max: 1000, placeholder: "alle", ariaLabel: `Wie viele Werte von ${r.zeilen[0]}`, value: most ?? "" });
    const sort = () => {
      if (!limit.reportValidity()) return;
      const [by, column] = r.namen[field.value] ?? [];
      go(layout, kind, [...unit, ...(by ? [["sortiert", by], ...(column ? [["sortspalte", column]] : []), ["richtung", direction.value], ...(limit.value ? [["hoechstens", limit.value]] : [])] : [["sortiert", ""]])]);
    };
    for (const input of [field, direction, limit]) input.addEventListener("change", sort);
    direction.disabled = limit.disabled = now < 0;
    box.append(el("div", { className: "merkmal" }, el("strong", { textContent: "Sortieren" }), field, el("div", {}, direction, el("label", {}, " nur die ersten ", limit))));
  }
  if (chosen.size) {
    const reset = el("button", { type: "button", textContent: "Zurück zum Bericht wie im Modell" });
    reset.addEventListener("click", () => { location.hash = address("bericht", name); });
    box.append(reset);
  }
  const save = (format, label) => saver(label, "/api/export", [["name", name], ["format", format], ...chosen], `${name}.${format}`);
  const kinds = [["tabelle", "Nur Tabelle"], ["linien", "Linien"], ["saeulen", "Säulen"], ["balken", "Balken"]];
  const now = kindOf(chosen, r);
  const select = el("select", {}, ...kinds.map(([value, textContent]) => el("option", { value, textContent, selected: value === now })));
  select.addEventListener("change", () => go(layout, select.value === (r.diagramm ?? "tabelle") ? null : select.value));
  const extra = [];
  if (r.umrechnung) {
    const [now, all] = r.umrechnung;
    const units = el("select", {}, ...[...all.map((u) => [u, u]), ["", "nicht umrechnen"]].map(([value, textContent]) => el("option", { value, textContent, selected: value === now })));
    units.addEventListener("change", () => go(layout, kind, [...(units.value === all[0] ? [] : [["in", units.value]]), ...order.filter(([n]) => n !== "in")]));
    extra.push(el("label", {}, "Umrechnen in ", units));
  }
  const date = r.stichtag ? [dayField(r.stichtag, (on) => go(layout, kind, order, on))] : [];
  return [...date, el("label", {}, "Diagramm ", select), ...extra, save("xlsx", "Als Excel-Datei"), save("csv", "Als CSV-Datei"), ...(chosen.size ? [keeper("bericht", name, chosen)] : []), box];
}

/** Filters as they are sent. */
const sent = (filters) => [...filters].flatMap(([of, limits]) => [["filter", of], ...limits]);

/** Several lists in the same order as one: what only a later list has stands behind what is before it there. */
function together(lists) {
  const all = [];
  for (const list of lists) {
    let at = 0;
    for (const item of list) {
      const known = all.findIndex(([value]) => value === item[0]);
      if (known < 0) all.splice(at, 0, item);
      at = (known < 0 ? at : known) + 1;
    }
  }
  return all;
}

/** The filter for one `Merkmal`. Its values in all these reports are asked for when it is opened. */
function filterBox(names, of, label, kind, periods, filters, day, go) {
  const now = filters.get(of) ?? [];
  const period = now.some(([n]) => n === "zeitraum");
  const box = el("details", { className: "filter" }, el("summary", { textContent: now.length ? "Filter (aktiv)" : "Filter", className: now.length ? "aktiv" : "" }));
  box.addEventListener("toggle", () => attempt(async () => {
    if (!box.open || box.children.length > 1) return;
    const answers = await Promise.all(names.map((name) => ask("/api/werte", { name, merkmal: of, ...(day ? { stichtag: day } : {}) })));
    if (box.children.length > 1) return;
    const mehr = answers.some((a) => a.mehr);
    // One report has them in order already, and a hierarchy keeps the order of its tree.
    const werte = kind === "knoten" ? together(answers.map((a) => a.werte)) : [...new Map(answers.flatMap((a) => a.werte))];
    if (names.length > 1 && kind !== "knoten") werte.sort(([a, x], [b, y]) => (a === "(leer)") - (b === "(leer)") || x.localeCompare(y, "de", { numeric: true }));
    const ends = kind === "bereich" ? ["von", "bis"].map((end) => el("input", { name: end, placeholder: end, ariaLabel: `${label} ${end}`, value: (period ? null : now.find(([n]) => n === end)?.[1]) ?? "" })) : [];
    const boxes = werte.map(([value, shown]) => {
      const tick = el("input", { type: "checkbox", value, checked: now.some(([n, v]) => (n === "wert" || n === "ausser") && v === value) });
      return el("label", {}, tick, ` ${shown}`);
    });
    // Whoever leaves out a few sees what comes later, too.
    const way = el("select", { ariaLabel: `Was angekreuzt ist bei ${label}` }, ...[["wert", "nur angekreuzte"], ["ausser", "alle außer angekreuzten"]].map(([value, textContent]) => el("option", { value, textContent, selected: now.some(([n]) => n === value) })));
    const find = el("input", { type: "search", placeholder: "Suchen", ariaLabel: `${label} suchen` });
    find.addEventListener("input", () => boxes.forEach((b) => { b.hidden = !b.textContent.toLowerCase().includes(find.value.trim().toLowerCase()); }));
    const clear = el("button", { type: "button", textContent: "Entfernen", hidden: !now.length });
    clear.addEventListener("click", () => { filters.delete(of); go(); });
    const times = el("select", { ariaLabel: `Zeitraum für ${label}` }, el("option", { value: "", textContent: "Zeitraum wählen" }),
      ...periods.map(([shown, limits], i) => el("option", { value: i, textContent: shown, selected: JSON.stringify(limits) === JSON.stringify(now) })));
    if (period && !times.value) times.append(el("option", { value: "eigener", textContent: "Eigener Zeitraum", selected: true }));
    times.addEventListener("change", () => {
      if (times.value) filters.set(of, periods[times.value][1]);
      else filters.delete(of);
      go();
    });
    const form = el("form", {}, ...(periods.length ? [times] : []), ...ends, ...(boxes.length ? [way] : []), ...(boxes.length > 12 ? [find] : []), el("div", { className: kind === "knoten" ? "werte baum" : "werte" }, ...boxes),
      ...(mehr ? [el("p", { textContent: "Es gibt noch mehr Werte." })] : []), el("button", { textContent: "Anwenden" }), clear);
    form.addEventListener("submit", (e) => {
      e.preventDefault();
      const limits = ends.filter((i) => i.value.trim()).map((i) => [i.name, i.value.trim()]);
      if (!limits.length && !boxes.some((b) => b.firstChild.checked) && period) return go();
      const ticked = boxes.map((b) => b.firstChild).filter((t) => t.checked).map((t) => [way.value, t.value]);
      if (limits.length && ticked.length) return say("Wähle entweder von und bis oder einzelne Werte.", true);
      filters.delete(of);
      if (limits.length || ticked.length) filters.set(of, [...limits, ...ticked]);
      go();
    });
    box.append(form);
  }));
  return box;
}

const KINDS = ["linien", "saeulen", "balken"];
/** Which chart is shown: what the reader chose, or what the model says. */
const kindOf = (chosen, r) => [chosen.get("diagramm"), r.diagramm].find((k) => k === "tabelle" || KINDS.includes(k)) ?? "tabelle";

/** The browser takes seconds to lay out tens of thousands of lines, and nobody reads them all. */
const LINES = 1000;

/** The table of a report with at most `most` lines and the last one, which can be the sum. A hierarchy is always whole. `open` gets the
 * line and the column of a cell that somebody wants to see the single rows of. */
function tableOf(r, most = LINES, open = null) {
  const data = r.hierarchie !== null || r.daten.length <= most + 1 ? r.daten : [...r.daten.slice(0, most), r.daten.at(-1)];
  const single = r.kennzahlen.length === 1;
  const top = el("tr", {}, ...r.zeilen.map((z) => head(z, { className: "links" })));
  for (const shown of r.werte) {
    for (const k of r.kennzahlen) top.append(head(!r.spalte ? k : single ? shown : `${shown} ${k}`));
  }
  const without = new Set(r.belege?.ohne);
  const places = [];
  const lines = data.map(([keys, cells, sum, , node], i) => {
    const line = i === data.length - 1 ? r.daten.length - 1 : i;
    const lit = r.lichter[line] ?? "";
    return el("tr", { className: sum || node ? "summe" : "" }, ...keys.map(rowHead), ...cells.map((c, k) => {
      const cell = el("td", {}, light(lit[k]), c);
      if (open && c && r.belege?.zellen[k] && !without.has(line)) places.push([cell, [line, k]]);
      return cell;
    }));
  });
  const table = el("table", {}, el("thead", {}, top), el("tbody", {}, ...lines));
  foldable(data.map((d, i) => [lines[i], d]), r.hierarchie, r.struktur);
  if (open) openable(table, places, open);
  return table;
}

/** Put something new in place of what `box` holds. Whoever reads there finds everything where it was. */
function redraw(box, work) {
  const frames = () => [box, ...box.querySelectorAll(".rahmen")];
  const focusable = () => [...box.querySelectorAll("button, summary, [tabindex]")];
  const scrolled = frames().map((f) => [f.scrollLeft, f.scrollTop]);
  const focus = focusable().indexOf(document.activeElement);
  // Charts are drawn once they are on the page. Until then it must not become shorter.
  box.style.minHeight = `${box.offsetHeight}px`;
  tip.hidden = true;
  work();
  frames().forEach((f, i) => { if (scrolled[i]) [f.scrollLeft, f.scrollTop] = scrolled[i]; });
  requestAnimationFrame(() => requestAnimationFrame(() => {
    box.style.minHeight = "";
    if (focus >= 0 && document.activeElement === document.body) focusable()[focus]?.focus({ preventScroll: true });
  }));
}

/** A large number is read faster without its decimals, unless the model asks for them. */
function short(shown, exact) {
  const [value, unit] = [number(shown), unitOf(shown)];
  return exact || value === null || Math.abs(value) < 10_000 ? shown : `${plain.format(Math.round(value))}${unit ? ` ${unit}` : ""}`;
}

/** The least width of a tile, and what is between two. */
const [TILE, GAP] = [400, 16];

/** How many columns `n` tiles get: as many as there is room for, or fewer if that leaves fewer places empty, but not a single one. */
function columnsFor(width, n) {
  const most = Math.max(1, Math.min(n, Math.floor((width + GAP) / (TILE + GAP))));
  let best = most;
  for (let k = most; k >= Math.max(2, most / 2); k -= 1) if (Math.ceil(n / k) * k - n < Math.ceil(n / best) * best - n) best = k;
  return best;
}

/** Put the tiles of a group into columns, each where it is highest, so that a long one leaves no gaps beside it. */
function arrange(group) {
  const tiles = [...group.children];
  let [count, at] = [0, []];
  const place = () => {
    if (!group.clientWidth) return;
    const now = columnsFor(group.clientWidth, tiles.length);
    // Once all of them have been drawn, none jumps to another column because a number has changed.
    const fixed = now === count && performance.now() > group.ready + 1000;
    if (now !== count) group.style.gridTemplateColumns = `repeat(${now}, minmax(0, 1fr))`;
    count = now;
    const ends = Array(count).fill(0);
    tiles.forEach((tile, i) => {
      // A few pixels are no reason to leave the order.
      if (!fixed) at[i] = ends.findIndex((e) => e <= Math.min(...ends) + 40);
      const height = Math.ceil(tile.offsetHeight) + GAP;
      tile.style.gridArea = `${ends[at[i]] + 1} / ${at[i] + 1} / span ${height} / auto`;
      ends[at[i]] += height;
    });
  };
  group.ready = Infinity;
  const watch = new ResizeObserver(place);
  tiles.forEach((t) => watch.observe(t));
}

/** Several reports on one page. Each tile is asked for by itself, so one that fails or takes long does not hold up the others. */
function showOverview([page, , tiles, choices, today], chosen) {
  const mine = turn;
  const { filters, day } = choiceOf(chosen);
  let on = today && day ? [["stichtag", day]] : [];
  const go = () => { location.hash = address("uebersicht", page, ...(on.length || filters.size ? [new URLSearchParams([...on, ...sent(filters)]).toString()] : [])); };
  const reports = [...new Set(tiles.map(([name]) => name))];
  const date = today ? [dayField(day ?? today, (value) => { on = value ? [["stichtag", value]] : []; go(); })] : [];
  $("aktionen").replaceChildren(...date, ...choices.map(([of, label, kind, periods]) =>
    el("div", { className: "merkmal schmal" }, el("strong", { textContent: label }), filterBox(reports, of, label, kind, periods, filters, day, go))), ...(chosen.size ? [keeper("uebersicht", page, chosen)] : []));
  const all = tiles.map(([name, kind, wide, own, only], at) => {
    // The filters of this tile hold beside those of the page.
    const now = [...on, ...only, ...sent(filters)];
    const title = own ?? app.berichte.find(([n]) => n === name)?.[1] ?? name;
    let body = el("div", { className: "leise", textContent: "Wird geladen …" });
    const about = el("p", { className: "leise" });
    const tile = el("section", { className: `kachel${wide ? " ganz" : ""}` },
      el("h3", {}, el("a", { href: address("bericht", name, ...(now.length ? [new URLSearchParams(now).toString()] : [])), textContent: title })), about, body);
    const put = (next) => {
      body.replaceWith(next);
      body = next;
    };
    const total = kind === "zahl";
    const part = { kind: "bericht", name, box: tile };
    part.refresh = async () => {
      try {
        const r = await ask(total ? "/api/gesamt" : "/api/bericht", [["name", name], ...now]);
        if (mine !== turn || !renewed(part, r)) return;
        redraw(tile, () => {
          Object.assign(about, { textContent: r.filter.join(" · "), title: r.filter_ganz ?? "" });
          if (!(total ? r.summen : r.daten).length) put(el("div", { className: "leise", textContent: now.length ? "Dazu gibt es keine Daten." : "Noch keine Daten." }));
          else if (total) put(el("div", {}, el("dl", {}, ...r.summen.map(([label, sum, exact, colour]) => el("div", {}, el("dt", { textContent: label }), el("dd", { title: sum }, light(colour), short(sum, exact) || "–")))), ...limits(r)));
          else put(kind === "tabelle" ? el("div", {}, el("div", { className: "rahmen" }, tableOf(r)), ...limits(r)) : chart(kind, name, r, { open: drills(name, now, r), one: JSON.stringify([page, at]) }));
        });
      } catch (e) {
        // Without a connection, what is there stays.
        if (!e.status && part.text) throw e;
        part.text = "";
        put(el("div", { className: "fehler", textContent: e instanceof TypeError ? "Die Plattform antwortet nicht." : e.message }));
        throw e;
      }
    };
    parts.push(part);
    const shown = renew(part);
    return { tile, wide, shown };
  });
  // A wide tile stands alone, those between two wide ones share the room.
  const groups = [];
  all.forEach((t, i) => {
    if (i === 0 || t.wide || all[i - 1].wide) groups.push([]);
    groups.at(-1).push(t);
  });
  $("inhalt").replaceChildren(el("div", { className: "kacheln" }, ...groups.map((g) => {
    const group = el("div", { className: "gruppe" }, ...g.map((t) => t.tile));
    arrange(group);
    Promise.allSettled(g.map((t) => t.shown)).then(() => { group.ready = performance.now(); });
    return group;
  })));
}

/** The model that runs here, and its release for the next server. */
async function showRelease(area, mine) {
  const show = (r) => {
    const button = el("button", { type: "button", textContent: "Diesen Stand freigeben" });
    button.addEventListener("click", () => attempt(async () => {
      button.disabled = true;
      try {
        const done = await ask("/api/stand", { bereich: area, zustimmung: r.kennung }, true);
        if (mine === turn) show(done);
      } finally {
        button.disabled = false;
      }
    }));
    const save = ({ name, datei }) => el("p", {}, el("a", { href: URL.createObjectURL(new Blob([datei], { type: "application/json" })), download: name, textContent: "Freigabe herunterladen" }));
    const select = el("select", {}, el("option", { value: "alles", textContent: "Ganzes Modell" }), ...r.bereiche.map(([n, label]) => el("option", { value: n, textContent: label, selected: n === area })));
    select.addEventListener("change", () => { location.hash = address("freigabe", select.value); });
    $("aktionen").replaceChildren(...(r.bereiche.length ? [el("label", {}, "Umfang ", select)] : []));
    $("hinweis").textContent = "Mit der Freigabe sagst du, dass dieser Stand hier geprüft ist. Der nächste Server nimmt dann genau ihn an.";
    $("inhalt").replaceChildren(
      el("p", { textContent: `Hier läuft Stand ${r.stand}, ausgeliefert von ${r.von} am ${r.am}. Den Namen des Stands hat ${r.von} angegeben, maßgeblich sind die Änderungen hier.` }),
      el("h3", { textContent: r.erste ? "Davon wurde hier bisher nichts freigegeben. Alles darin" : "Seit der letzten Freigabe geändert" }),
      el("pre", { textContent: r.unterschied.trimEnd() || "nichts" }),
      ...(r.freigabe ? [el("p", { textContent: `Freigegeben von ${r.freigabe.von} am ${r.freigabe.am}.` }), save(r.freigabe)]
        : r.gehtnicht ? [el("p", { textContent: r.gehtnicht })] : [button]));
  };
  const first = await ask("/api/stand", area ? { bereich: area } : {}, true);
  if (mine === turn) show(first);
}

const ABOUT = [["alle", "Alles"], ["rechte", "Rechte"], ["modell", "Modell"], ["daten", "Daten"], ["planung", "Planung"], ["zugriff", "Zugriffe"]];

/** Who changed what and when, the newest first. */
async function showProtocol(kind, mine) {
  const more = el("button", { type: "button", textContent: "Ältere zeigen" });
  const body = el("tbody", {});
  let last = null;
  const load = async () => {
    const r = await ask("/api/protokoll", [["art", kind], ...(last ? [["vor", last]] : [])]);
    if (mine !== turn) return;
    for (const [time, shown, user, about, text] of r.zeilen) {
      last = time;
      const [first, ...details] = text.trimEnd().split("\n");
      const what = el("td", { className: "links" }, details.length ? el("details", {}, el("summary", { textContent: first }), el("pre", { textContent: details.join("\n") })) : first);
      body.append(el("tr", {}, el("td", { className: "links", textContent: shown }), el("td", { className: "links", textContent: user }), el("td", { className: "links", textContent: ABOUT.find(([n]) => n === about)?.[1] ?? about }), what));
    }
    more.hidden = !r.mehr;
  };
  more.addEventListener("click", () => attempt(load));
  const select = el("select", {}, ...ABOUT.map(([n, label]) => el("option", { value: n, textContent: label, selected: n === kind })));
  select.addEventListener("change", () => { location.hash = address("protokoll", select.value); });
  $("hinweis").textContent = kind === "zugriff" ? "Wer sich wann angemeldet oder Daten als Datei gespeichert hat, und was abgelehnt wurde." : "Wer wann Rechte, Modell und Daten geändert hat. Hier lässt es sich nicht ändern. Anmeldungen und Exporte stehen unter 'Zugriffe'.";
  $("aktionen").replaceChildren(el("label", {}, "Zeigen ", select));
  await load();
  if (mine !== turn) return;
  const top = el("tr", {}, ...["Zeit", "Wer", "Bereich", "Was"].map((h) => head(h, { className: "links" })));
  $("inhalt").replaceChildren(body.children.length ? el("table", { className: "protokoll" }, el("thead", {}, top), body) : el("p", { textContent: "Noch keine Einträge." }), more);
}

function showReport(name, chosen, first) {
  const mine = turn;
  const part = { kind: "bericht", name, box: $("inhalt") };
  let fields = "";
  let most = LINES;
  const count = (n) => n.toLocaleString("de-DE");
  const show = (r) => {
    $("hinweis").textContent = [r.kennzahlen.join(", ") + (r.spalte ? ` nach ${r.spalte}` : ""), ...r.filter].join(" · ");
    $("hinweis").title = r.filter_ganz ?? "";
    // A filter that somebody is choosing stays.
    const now = JSON.stringify({ ...r, zustand: null, filter: null, filter_ganz: null, werte: null, daten: null });
    if (now !== fields) $("aktionen").replaceChildren(...reportActions(name, chosen, r));
    fields = now;
    say("");
    if (!r.daten.length) return $("inhalt").replaceChildren(el("p", { textContent: choiceOf(chosen).filters.size ? "Mit diesen Filtern gibt es keine Daten." : "Der Bericht hat noch keine Daten." }));
    const kind = kindOf(chosen, r);
    const table = el("div", { className: "rahmen" });
    const more = el("button", { type: "button", textContent: `Weitere ${count(LINES)} Zeilen zeigen` });
    const rest = el("p", { className: "leise" });
    const draw = () => {
      table.replaceChildren(tableOf(r, most, r.belege && ((line, cell) => attempt(() => showDocuments(name, chosen, r, line, cell)))));
      pin(table);
      const left = r.hierarchie !== null ? 0 : r.daten.length - most - 1;
      if (left <= 0) return rest.remove();
      rest.replaceChildren(`Zu sehen sind die ersten ${count(most)} von ${count(r.daten.length)} Zeilen und die letzte. Alle stehen in der Excel- und der CSV-Datei. `, more);
    };
    more.addEventListener("click", () => {
      most += LINES;
      draw();
    });
    $("inhalt").replaceChildren(...(kind === "tabelle" ? [] : [chart(kind, name, r, { open: drills(name, chosen, r) })]), rest, table, ...limits(r), ...(r.belege ? [el("p", { className: "leise grenzen", textContent: "Ein Klick auf eine Zahl zeigt ihre Belege." })] : []));
    draw();
  };
  part.refresh = async () => {
    const r = await ask("/api/bericht", [["name", name], ...chosen]);
    if (mine === turn && renewed(part, r)) redraw(part.box, () => show(r));
  };
  parts = [part];
  renewed(part, first);
  show(first);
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

/** Do `work`, which makes the fields in `box` anew, and put back what was typed there. */
function keepFields(box, work) {
  const fields = () => {
    const seen = new Map();
    for (const f of box.querySelectorAll("input:not([type=checkbox], [type=file]), details")) {
      const name = `${f.closest("form")?.textContent ?? ""}/${f.ariaLabel ?? f.parentElement.textContent}/${f.tagName}`;
      seen.set(seen.has(name) ? `${name}/${seen.size}` : name, f);
    }
    return seen;
  };
  const before = fields();
  const focus = document.activeElement;
  work();
  for (const [name, f] of fields()) {
    const old = before.get(name);
    if (!old) continue;
    if (f.tagName === "DETAILS") f.open = old.open;
    else f.value = old.value;
    if (old !== focus || f === focus) continue;
    f.focus({ preventScroll: true });
    f.setSelectionRange?.(old.selectionStart, old.selectionEnd);
  }
}

/** Show what others have changed. It waits for the user's own entries, and then nothing of theirs is lost. */
function refreshMask(at, mine) {
  const busy = () => mine !== turn || waiting > 0 || changing > 0;
  const done = queue.then(async () => {
    if (busy()) return;
    const m = await ask("/api/planung", asked(at));
    // Otherwise the next look comes back to it.
    if (!busy() && renewed(at.part, m)) showMask(at, m, true);
  });
  queue = done.catch(() => {});
  return done;
}

/** With `unasked` the user did nothing, so everything that they are doing goes on. */
function showMask(at, m, unasked = false) {
  renewed(at.part, m);
  const unsaved = unasked ? [...$("inhalt").querySelectorAll("input[data-key]")].filter((i) => i.value.trim() !== i.seen) : [];
  for (const { key } of unsaved) {
    // Somebody else has removed the last value of the line or column in which the user is typing.
    const mine = added.get(address(at.name, at.version, ...(at.draft ? ["entwurf"] : [])));
    const row = m.spalte ? key.slice(0, -1) : key;
    if (!isSum(row) && !m.daten.some(([keys]) => same(keys, row)) && !mine.rows.some((r) => same(r, row))) mine.rows.push(row);
    const column = [key.at(-1)];
    if (m.spalte && !isSum(column) && !m.werte.some((w) => same([w], column)) && !mine.columns.some((c) => same([c], column))) mine.columns.push(column[0]);
  }
  const empty = m.daten.every(([, cells]) => cells.every(([, plan]) => /^[0,]*$/.test(plan)));
  const mine = withAdded(at, m);
  at.stand = m.stand;
  const again = () => attempt(async () => showMask(at, await ask("/api/planung", asked(at))));
  $("hinweis").textContent = `${m.kennzahl}. Im Feld steht der Plan, darunter das Ist. ${at.change ? "Eine neue Summe wird auf die Werte verteilt." : "Du kannst diese Planung ansehen, aber nicht ändern."}${at.draft ? " Das ist dein Entwurf. Andere sehen ihn erst, wenn du ihn veröffentlichst." : ""}`;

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
  const actions = [el("label", {}, "Version ", version)];
  if (at.change) actions.push(el("label", { title: "Deine Änderungen siehst nur du, bis du sie veröffentlichst" }, draft, " Entwurf"));
  if (at.draft && m.daten.some(([, cells]) => cells.some((c) => c[2]))) {
    const publish = el("button", { type: "button", textContent: "Veröffentlichen", title: "Alle sehen dann deine Änderungen" });
    publish.addEventListener("click", () => change(at, "/api/veroeffentlichen", {}));
    const discard = el("button", { type: "button", textContent: "Entwurf verwerfen" });
    discard.addEventListener("click", () => change(at, "/api/verwerfen", {}));
    actions.push(publish, discard);
  }
  // While a version is submitted or locked, nobody can enter anything in it.
  const writable = at.change && !m.gesperrt;
  if (writable) actions.push(adder("Zeile hinzufügen", m.zeilen, (key) => mine.rows.push(key)));
  if (writable && m.spalte && !m.vollstaendig) actions.push(adder("Spalte hinzufügen", [m.spalte], (key) => mine.columns.push(key[0])));
  if (m.rueckgaengig && writable) {
    const undo = el("button", { type: "button", textContent: "Rückgängig", title: "Nimmt deine letzte Eingabe zurück" });
    undo.addEventListener("click", () => change(at, "/api/rueckgaengig", {}));
    actions.push(undo);
  }
  const state = m.freigabe?.verlauf.at(-1);
  const closed = ["eingereicht", "freigegeben"].includes(state?.[0]);
  if (m.freigabe && !at.draft) actions.push(approval(at, m.freigabe));
  if (closed) {
    // Only another step opens it again.
  } else if (m.sperren) {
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
  actions.push(saver("Als Excel-Datei", "/api/vorlage", asked(at), `${at.name}_${at.version}.xlsx`));
  if (at.change && !m.gesperrt) {
    const pick = el("input", { type: "file", accept: ".xlsx", hidden: true });
    pick.addEventListener("change", () => { if (pick.files.length) loadFile(at, pick.files[0]); });
    const load = el("button", { type: "button", textContent: "Excel-Datei einlesen", title: "Zeigt, was du in der gespeicherten Datei geändert hast, und übernimmt es dann" });
    load.addEventListener("click", () => { pick.value = ""; pick.click(); });
    actions.push(load, pick);
  }
  if (at.forecast) actions.push(forecastButton(at, writable));
  if (at.change && at.functions.length && !m.gesperrt) actions.push(functionList(at));
  const drafts = m.daten.some(([, cells]) => cells.some((c) => c[2]));
  const possible = JSON.stringify([m.zeilen, m.spalte, m.vollstaendig, m.rueckgaengig, m.freigabe, m.sperren, m.gesperrt, m.spalten_gesperrt, m.spalten_fest, drafts, empty, at.versions, at.scenarios, at.change, at.copy, at.functions, at.forecast]);
  if (!unasked) $("aktionen").replaceChildren(...actions);
  else if (possible !== at.possible) keepFields($("aktionen"), () => $("aktionen").replaceChildren(...actions));
  at.possible = possible;

  const field = ([actual, plan, drafted, fixed, unit = ""], key, row, column) => {
    const input = el("input", { value: plan, inputMode: "decimal", autocomplete: "off" });
    input.ariaLabel = `Plan ${key.map((k) => k[0]).join(", ")}`;
    input.dataset.at = `${row}/${column}`;
    input.dataset.key = JSON.stringify(key.map((k) => k[1]));
    // Not disabled, because comments belong to locked values too.
    input.readOnly = !at.change || fixed === true || m.gesperrt || m.spalten_gesperrt[column] === true || m.spalten_fest[column] === true;
    const id = input.dataset.key;
    const about = m.kommentare.filter(([of]) => JSON.stringify(of) === id);
    if (!isSum(key)) input.addEventListener("focus", () => showComments(at, key, about));
    input.key = key;
    input.seen = plan;
    input.sent = plan;
    // A field that was filled again after an answer sends no "change", so leaving it counts too.
    for (const event of ["change", "blur"]) input.addEventListener(event, () => save(at, key, input));
    const className = isSum(key) ? "plan summe" : drafted ? "plan entwurf" : "plan";
    return el("td", { className: about.length ? `${className} kommentiert` : className }, input, el("span", { className: "ist", textContent: `${actual} ${unit}`.trim() }));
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
  foldable(m.daten.map((d, i) => [lines[i], d]), m.hierarchie, m.struktur);
  const bottom = el("tr", {}, ...m.zeilen.map((_, i) => el("th", { scope: "row", className: "summe links", textContent: i ? "" : "Summe" })));
  const every = m.zeilen.map(() => ALL);
  m.summen.forEach((cell, column) => bottom.append(field(cell, m.spalte ? [...every, m.werte[column]] : every, m.daten.length, column)));
  if (m.spalte) bottom.append(field(m.gesamt, [...every, ALL], m.daten.length, m.summen.length));

  const commented = $("kommentare").of;
  if ($("kommentare").firstChild && commented) {
    const id = JSON.stringify(commented.map((k) => k[1]));
    const show = () => showComments(at, commented, m.kommentare.filter(([of]) => JSON.stringify(of) === id));
    if (unasked) keepFields($("kommentare"), show);
    else show();
  }

  // The table is new, but the user is still in the same place of it, perhaps while typing.
  const old = document.activeElement?.dataset?.key ? document.activeElement : null;
  const typed = old && old.value !== old.sent ? old.value : null;
  const scrolled = [$("inhalt").scrollLeft, $("inhalt").scrollTop];
  replacing = true;
  $("inhalt").replaceChildren(el("table", {}, el("thead", {}, top), el("tbody", {}, ...lines, ...(m.struktur ? [] : [bottom]))));
  replacing = false;
  const pinned = pin($("inhalt"));
  // Whoever opens the form begins where something can be entered.
  const open = m.spalte ? m.spalten_fest.indexOf(false) : -1;
  if (!at.shown && open > 0) scrolled[0] = top.cells[m.zeilen.length + open].offsetLeft - top.cells[0].offsetLeft - pinned;
  at.shown = true;
  [$("inhalt").scrollLeft, $("inhalt").scrollTop] = scrolled;
  const fieldOf = (old) => [...document.querySelectorAll("input[data-key]")].find((i) => i.dataset.key === old.dataset.key);
  for (const old of unsaved) {
    const input = fieldOf(old);
    if (!input) continue;
    // The user has not seen a new value below, so saving must be refused if there is one.
    Object.assign(input, { value: old.value, seen: old.seen });
    // This one was refused already. It is not sent again by itself.
    if (old.ariaInvalid) Object.assign(input, { sent: old.sent, ariaInvalid: "true" });
  }
  const input = old && fieldOf(old);
  if (!input) return;
  input.focus({ preventScroll: true });
  if (unasked) return input.setSelectionRange(old.selectionStart, old.selectionEnd);
  if (typed === null) input.select();
  else input.value = typed;
}

/** Something else than an entry that changes the planning. It waits for the entries before it. */
function change(at, path, values) {
  const mine = turn;
  changing += 1;
  queue = queue.then(() => attempt(async () => {
    try {
      const { meldung, maske } = await ask(path, [...Object.entries(asked(at)), ...(at.draft ? [["stand", at.stand]] : []), ...(Array.isArray(values) ? values : Object.entries(values))], true);
      if (mine !== turn) return;
      showMask(at, maske);
      say(meldung);
    } catch (e) {
      if (e.status === 409 && mine === turn) showMask(at, await ask("/api/planung", asked(at)));
      throw e;
    } finally {
      changing -= 1;
    }
  }));
}

/** Entries are saved one after the other, in the order in which they were made. */
let queue = Promise.resolve();
let waiting = 0;
/** Other changes that are under way or wait. */
let changing = 0;
let failures = [];
let replacing = false;

/** By what to spread a sum if some months have no values. Resolves to nothing if it is not to be saved. */
function askBasis(key, entry, { grund, moeglich, vorschlag }) {
  const parts = key.filter(([, v]) => !v?.alle).map(([shown]) => shown);
  const name = parts.length ? ` für ${parts.join(", ")}` : "";
  const choice = ([id, how]) => el("label", {}, el("input", { type: "radio", name: "grundlage", value: id, checked: id === vorschlag }), how[0].toUpperCase() + how.slice(1));
  const form = el("form", { method: "dialog" },
    el("h2", { id: "wahl_titel", textContent: `${entry}${name} verteilen` }),
    el("p", { textContent: `${grund} Wonach soll die Summe verteilt werden?` }),
    ...moeglich.map(choice),
    el("div", { className: "knoepfe" }, el("button", { value: "ja", textContent: "Verteilen" }), el("button", { value: "", textContent: "Abbrechen" })));
  return modal(form, "wahl_titel", form.querySelector("input:checked")).then((yes) => (yes ? form.elements.grundlage.value : null));
}

/** Show a form over the page, with the focus on `first`. Resolves to whether the button "ja" ended it. */
function modal(form, title, first) {
  const dialog = el("dialog", {}, form);
  dialog.setAttribute("aria-labelledby", title);
  document.body.append(dialog);
  const leave = () => dialog.close("");
  addEventListener("hashchange", leave);
  return new Promise((done) => {
    dialog.addEventListener("close", () => {
      removeEventListener("hashchange", leave);
      done(dialog.returnValue === "ja");
      dialog.remove();
    });
    dialog.showModal();
    first.focus();
  });
}

/** What a file would change. Resolves to the cells whose value counts although somebody has changed it meanwhile, or to nothing. */
async function askLoad({ merkmale, kennzahl, anzahl, werte, geaendert, konflikte, hinweise }, again) {
  const table = (heads, lines) => el("div", { className: "liste" }, el("table", {}, el("thead", {}, el("tr", {}, ...heads.map((h, i) => head(h, i < merkmale.length ? { className: "links" } : {})))), el("tbody", {}, ...lines)));
  const names = (keys) => keys.map((k) => el("th", { scope: "row", className: "links", textContent: k }));
  const cell = (textContent) => el("td", { textContent });
  const boxes = konflikte.map(([keys, , , , place]) => el("input", { type: "checkbox", value: place, ariaLabel: `Meinen Wert nehmen für ${keys.join(", ")}` }));
  const yes = el("button", { value: "ja" });
  const count = () => {
    const n = anzahl + boxes.filter((b) => b.checked).length;
    yes.textContent = n === 1 ? "1 Wert übernehmen" : `${n} Werte übernehmen`;
    yes.disabled = n === 0;
  };
  boxes.forEach((b) => b.addEventListener("change", count));
  count();
  const more = (all, shown, rest) => (all > shown.length ? [el("p", { textContent: `Gezeigt sind ${shown.length} von ${all}. ${rest}` })] : []);
  const form = el("form", { method: "dialog" },
    el("h2", { id: "datei_titel", textContent: "Das ändert die Datei" }),
    ...(again ? [el("p", { className: "fehler", textContent: again })] : []),
    ...(werte.length ? [table([...merkmale, `${kennzahl} jetzt`, "neu"], werte.map(([keys, before, after, fresh]) => el("tr", {}, ...names(keys), cell(fresh ? "noch kein Wert" : before), cell(after)))),
      ...more(anzahl, werte, "Übernommen werden alle.")] : []),
    ...(konflikte.length ? [el("h3", { textContent: "Inzwischen von anderen geändert" }),
      el("p", { textContent: "Diese Werte bleiben, wie sie jetzt sind. Kreuze an, wo dein Wert gelten soll." }),
      table([...merkmale, "als du gespeichert hast", "jetzt", "deiner", "deinen nehmen"], konflikte.map(([keys, old, now, mine], i) => el("tr", {}, ...names(keys), cell(old), cell(now), cell(mine), el("td", {}, boxes[i])))),
      ...more(geaendert, konflikte, "Die übrigen bleiben, wie sie jetzt sind.")] : []),
    ...(hinweise ? [el("p", { textContent: hinweise })] : []),
    el("div", { className: "knoepfe" }, yes, el("button", { value: "", textContent: "Abbrechen" })));
  form.classList.add("vorschau");
  if (!await modal(form, "datei_titel", yes.disabled ? form.querySelector("button[value='']") : yes)) return null;
  return boxes.filter((b) => b.checked).map((b) => b.value);
}

/** Show what a filled form would change, and enter it once the user agrees. It waits for the entries before it. */
function loadFile(at, file) {
  const mine = turn;
  changing += 1;
  queue = queue.then(() => attempt(async () => {
    try {
      // A copy, because Excel may save the file again while the user looks at the changes.
      const copy = new Blob([await file.arrayBuffer()]);
      const send = (more) => ask("/api/einlesen", [...Object.entries(asked(at)), ...more], true, copy);
      for (let again = ""; ;) {
        const { vorschau } = await send([]);
        if (mine !== turn) return;
        if (!vorschau.anzahl && !vorschau.geaendert) return say(`Die Datei ändert nichts. ${vorschau.hinweise}`.trim());
        const chosen = await askLoad(vorschau, again);
        if (mine !== turn) return;
        if (!chosen) return say("Nicht eingelesen, die Planung ist wie vorher.");
        try {
          const { meldung, maske } = await send([["gesehen", vorschau.stand], ["nimm", chosen.join(",")]]);
          if (mine !== turn) return;
          showMask(at, maske);
          return say(meldung);
        } catch (e) {
          if (e.status !== 409) throw e;
          again = e.message;
        }
      }
    } finally {
      changing -= 1;
    }
  }));
}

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
      let answer = await ask("/api/planung", values, true);
      if (answer.wahl) {
        const basis = mine === turn ? await askBasis(key, entry, answer.wahl) : null;
        answer = basis ? await ask("/api/planung", [...values, ["grundlage", basis]], true)
          : { meldung: "Nicht gespeichert, die Summe ist wie vorher.", maske: await ask("/api/planung", asked(at)) };
        // Behind it entries may wait that keep the table as it is.
        if (!basis) input.value = input.sent = input.seen;
      }
      ({ meldung: done, maske: mask } = answer);
      if (input.sent === entry) input.seen = entry;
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

/** Runs that are open on the page, and failed ones that were opened for the reader once. */
const opened = new Set();
const shownFailures = new Set();

/** Runs, what each did to which table, and how fresh the tables are. With `only` for one table. */
async function showRuns(only, mine) {
  let most = 50;
  const box = el("div", { className: "laeufe" });
  const part = { kind: "laeufe", name: only || "alle", box };
  const count = (n) => n.toLocaleString("de-DE");
  const link = (table) => el("a", { href: address("laeufe", table), textContent: table });
  const plain = (text, className = "links") => el("td", { className, textContent: text });
  const mood = (result) => el("span", { className: `stand ${{ Fehler: "fehler", "mit Hinweisen": "hinweis", "zu alt": "hinweis" }[result] ?? "gut"}`, textContent: result });
  const grid = (heads, rows) => el("div", { className: "rahmen" }, el("table", {},
    el("thead", {}, el("tr", {}, ...heads.map(([h, right]) => head(h, { className: right ? "" : "links" })))), el("tbody", {}, ...rows)));
  const load = async (table, area, title) => {
    say(table ? `'${table}' wird neu geladen …` : area ? `${title} wird geladen …` : "Lädt …");
    const done = ask("/api/ausfuehren", table ? { tabelle: table } : area ? { bereich: area } : {}, true);
    // The run shows as soon as it has begun.
    setTimeout(() => attempt(look), 300);
    try {
      const { hinweise } = await done;
      if (mine === turn) say([table ? `'${table}' ist neu geladen.` : area ? `${title} ist geladen.` : "Modell und Daten sind geladen.", ...hinweise].join("\n"));
    } finally {
      // After a failure there is something new as well.
      await look();
    }
  };
  const button = (label, table, busy) => {
    const b = el("button", { type: "button", textContent: label, disabled: busy });
    if (table) Object.assign(b, { ariaLabel: `${table} ganz neu laden`, title: "Liest diese Tabelle ganz neu und berechnet, was auf ihr aufbaut" });
    b.addEventListener("click", () => attempt(() => load(table)));
    return b;
  };
  const running = (l) => el("section", { className: "karte" },
    el("strong", { textContent: `Gerade läuft: ${l.anlass}, ${l.nutzer}, seit ${l.dauer}` }),
    el("progress", { max: Math.max(1, l.tabellen), value: l.fertig, ariaLabel: "Fortschritt" }),
    el("p", { textContent: `${l.fertig} von ${l.tabellen} Tabellen berechnet. ${l.jetzt ? `Gerade: ${l.jetzt[0]}${l.jetzt[1] ? ` aus ${l.jetzt[1]}` : ""}, seit ${l.jetzt[2]}.` : l.tabellen && l.fertig === l.tabellen ? "Das Ergebnis wird gespeichert." : ""}` }));
  const table = (busy) => (t) => el("tr", {},
    el("th", { scope: "row" }, only ? t.tabelle : link(t.tabelle)),
    el("td", { className: "links" }, mood(t.fehler_seit ? "Fehler" : t.zu_alt ? "zu alt" : t.geaendert || t.zeilen ? "in Ordnung" : "noch leer"), t.fehler_seit ? el("p", { className: "fehler", textContent: `seit ${t.fehler_seit}${only ? `: ${t.fehler}` : ""}` }) : t.zu_alt ? el("p", { className: "leise", textContent: `höchstens ${t.zu_alt}` }) : ""),
    plain(t.geaendert ?? (t.zeilen ? "nicht aufgezeichnet" : "–")), plain(t.bis ?? "–"), plain(count(t.zeilen), ""),
    el("td", {}, t.aussortiert ? el("a", { href: address("laeufe", t.tabelle), textContent: count(t.aussortiert) }) : "–"),
    plain(t.quelle || "berechnet"), el("td", {}, button("Neu laden", t.tabelle, busy)));
  const step = ([name, from, read, fresh, changed, removed, aside, rows, took, result, message]) => el("tr", {},
    el("th", { scope: "row" }, only ? name : link(name)), el("td", { className: "links" }, mood(result)), plain(read === null ? "–" : count(read), ""),
    ...[fresh, changed, removed, aside, rows].map((n) => plain(count(n), "")), plain(took, ""), el("td", { className: "links text" }, el("p", { textContent: message }), from ? el("p", { className: "leise", textContent: `aus ${from}` }) : ""));
  const remember = (details, id) => {
    details.addEventListener("toggle", () => (details.open ? opened.add(id) : opened.delete(id)));
    return details;
  };
  const run = (l) => {
    // What was read counts, not what was computed from it once more.
    const read = l.schritte.filter((s) => s[2] !== null);
    const sum = (at) => read.reduce((all, s) => all + s[at], 0);
    const about = [[sum(2), "gelesen"], [sum(3), "neu"], [sum(4), "geändert"], [sum(6), "aussortiert"]].filter(([n]) => n).map(([n, what]) => `${count(n)} ${what}`).join(", ");
    const line = el("details", { className: "lauf", open: opened.has(l.lauf) },
      el("summary", {}, el("span", { textContent: l.beginn }), mood(l.ergebnis), el("span", { textContent: `${l.anlass}, ${l.nutzer}` }), el("span", { textContent: l.dauer }),
        el("span", { className: "leise", textContent: about || (l.ergebnis === "Fehler" ? l.meldung.split("\n")[0] : l.schritte.length ? `${l.schritte.length} berechnet` : "nichts Neues") })),
      // What a step says stands beside it.
      l.meldung && !l.schritte.length ? el("p", { className: "text", textContent: l.meldung }) : "",
      l.ergebnis === "Fehler" ? el("p", { className: "leise", textContent: "Nichts aus diesem Lauf ist gespeichert, alle Tabellen sind wie vorher." }) : "",
      l.schritte.length ? grid([["Tabelle"], ["Ergebnis"], ["Gelesen", 1], ["Neu", 1], ["Geändert", 1], ["Entfernt", 1], ["Aussortiert", 1], ["Zeilen danach", 1], ["Dauer", 1], ["Was geschah"]], l.schritte.map(step)) : "");
    return remember(line, l.lauf);
  };
  /** What starts runs by itself: the clock, new files or other runs. */
  const control = (all, busy) => grid([["Was"], ["Startet"], ["Letzter Lauf"], ["Als Nächstes"], [""]], all.map(([area, title, rule, last, next]) => {
    const start = el("button", { type: "button", textContent: "Jetzt laden", ariaLabel: `${title} jetzt laden`, disabled: busy });
    start.addEventListener("click", () => attempt(() => load("", area, title)));
    return el("tr", {}, el("th", { scope: "row" }, title), plain(rule, "links text"),
      el("td", { className: "links" }, last ? mood(last[1]) : "–", last ? el("p", { className: "leise", textContent: last[0] }) : ""), plain(next, "links text"), el("td", {}, start));
  }));
  const told = (all) => el("div", { className: "nachrichten" },
    el("p", { className: "leise", textContent: all.length ? "Wenn Daten nicht wie geplant laden, geht eine Nachricht an:" : `Niemand bekommt eine Nachricht, wenn Daten nicht wie geplant laden. Einrichten: ${onServer("nachricht")}` }),
    ...all.map(([name, way, failed]) => el("p", {}, `${name}: ${way}`, failed ? el("span", { className: "fehler", textContent: ` ging zuletzt nicht: ${failed}` }) : "")));
  const show = (r) => {
    const busy = r.laufend !== null;
    $("hinweis").textContent = app.naechster ? `Nächster Lauf nach Zeitplan: ${app.naechster}` : r.steuerung.length ? "Was von selbst startet, steht unter Ladesteuerung." : "Es gibt keinen Zeitplan für ganze Läufe.";
    const failed = r.laeufe[0]?.ergebnis === "Fehler" && !only;
    if (failed && !shownFailures.has(r.laeufe[0].lauf)) {
      shownFailures.add(r.laeufe[0].lauf);
      opened.add(r.laeufe[0].lauf);
    }
    // Computed tables follow from the loaded ones, so they are worth a look only if something is wrong.
    const main = r.tabellen.filter((t) => only || t.roh || t.fehler_seit || t.zu_alt);
    const others = r.tabellen.filter((t) => !main.includes(t));
    const tables = (all) => grid([["Tabelle"], ["Zustand"], ["Zuletzt geändert"], ["Reicht bis"], ["Zeilen", 1], ["Aussortiert", 1], ["Woher"], [""]], all.map(table(busy)));
    $("aktionen").replaceChildren(...(only ? [el("a", { href: "#laeufe/alle", textContent: "Alle Tabellen" })] : [button(failed ? "Lauf wiederholen" : "Jetzt laden", "", busy), ...(app.hochladen ? [el("a", { href: "#hochladen/alle", textContent: "Dateien hochladen" })] : [])]));
    const more = el("button", { type: "button", textContent: "Ältere zeigen", hidden: !r.mehr });
    more.addEventListener("click", () => attempt(() => { most += 200; return part.refresh(); }));
    const aside = only && r.aussortiert_alle ? [
      el("h3", { textContent: `Aussortierte Zeilen: ${count(r.aussortiert_alle)}` }),
      ...(r.aussortiert_alle > r.aussortiert.length ? [el("p", { className: "leise", textContent: `Zu sehen sind die ersten ${count(r.aussortiert.length)}. Alle stehen in der Excel-Datei.` })] : []),
      el("p", {}, saver("Als Excel-Datei", "/api/aussortiert.xlsx", { tabelle: only }, `${only}_aussortiert.xlsx`)),
      grid([["Lieferung"], ["Zeile"], ["Spalte"], ["Wert"], ["Grund"]], r.aussortiert.map((v) => el("tr", {}, ...v.map((t, i) => plain(t, i > 2 ? "links text" : "links")))))] : [];
    box.replaceChildren(...(busy ? [running(r.laufend)] : []),
      ...(only || !r.steuerung.length ? [] : [el("h3", { textContent: "Ladesteuerung" }), control(r.steuerung, busy)]),
      el("h3", { textContent: only ? "Stand der Daten" : "Geladene Tabellen" }),
      tables(main),
      others.length ? remember(el("details", { className: "lauf", open: opened.has("berechnet") }, el("summary", {}, el("span", { textContent: `Berechnete Tabellen: ${others.length}` })), tables(others)), "berechnet") : "",
      ...(only ? [] : [told(r.nachrichten)]), ...aside, el("h3", { textContent: "Läufe" }),
      ...(r.laeufe.length ? r.laeufe.map(run) : [el("p", { textContent: "Noch keiner." })]), more);
  };
  part.refresh = async () => {
    const r = await ask("/api/laeufe", { tabelle: only, anzahl: most });
    if (mine === turn && renewed(part, r)) redraw(box, () => show(r));
  };
  await part.refresh();
  if (mine !== turn) return;
  $("inhalt").replaceChildren(box);
  parts = [part];
}

/** So much of a file is sent at once. */
const PIECE = 1 << 20;

/** What a file would change. Resolves to whether the user wants that. */
async function askTake({ datei, groesse, ersetzt, tabellen }) {
  const count = (n) => n.toLocaleString("de-DE");
  const plain = (text, className = "links") => el("td", { className, textContent: text });
  const form = el("form", { method: "dialog" },
    el("h2", { id: "datei_titel", textContent: "Das ändert die Datei" }),
    el("p", { textContent: `Auf dem Server heißt sie ${datei}, ${groesse}.${ersetzt ? ` Sie ersetzt die Datei dort mit ${ersetzt}, die schon geladen ist.` : ""}` }),
    el("div", { className: "liste" }, el("table", {},
      el("thead", {}, el("tr", {}, ...["Tabelle", "Zeilen jetzt", "danach", "Was geschieht"].map((h, i) => head(h, { className: i === 1 || i === 2 ? "" : "links" })))),
      el("tbody", {}, ...tabellen.map(([table, before, after, note]) => el("tr", {}, el("th", { scope: "row", className: "links", textContent: table }),
        plain(before === null ? "neu" : count(before), ""), plain(count(after), ""), plain(note)))))),
    ...tabellen.flatMap(([table, , , , warnings]) => warnings.map((w) => el("p", { className: "hinweis", textContent: `${table}: ${w}` }))),
    el("div", { className: "knoepfe" }, el("button", { value: "ja", textContent: "Übernehmen und laden" }), el("button", { value: "", textContent: "Abbrechen" })));
  form.classList.add("vorschau");
  return modal(form, "datei_titel", form.querySelector("button"));
}

/** The tables that the user may send files for, each with a button for it. */
async function showUploads(mine) {
  const box = el("div", { className: "laeufe" });
  const part = { kind: "hochladen", name: "alle", box };
  let busy = false;
  const send = async (table, file) => {
    busy = true;
    box.querySelectorAll("button").forEach((b) => { b.disabled = true; });
    const bar = el("progress", { max: file.size, value: 0, ariaLabel: "Fortschritt" });
    box.prepend(bar);
    let id = null;
    try {
      say(`'${file.name}' wird hochgeladen …`);
      ({ lieferung: id } = await ask("/api/hochladen", { tabelle: table, name: file.name, groesse: file.size }, true, ""));
      for (let at = 0; at < file.size; at += PIECE) {
        // Whoever has left the page does not want it any more.
        if (mine !== turn) return;
        await ask("/api/hochladen", { lieferung: id, ab: at }, true, file.slice(at, at + PIECE));
        bar.value = Math.min(file.size, at + PIECE);
      }
      bar.removeAttribute("value");
      say("Der Server prüft, was sich ändern würde …");
      const preview = await ask("/api/lieferung", { lieferung: id }, true);
      if (mine !== turn) return;
      bar.hidden = true;
      say("");
      if (!await askTake(preview)) return mine === turn && say("Nicht übernommen, alles ist wie vorher.");
      say("Die Datei wird geladen …");
      const { datei, hinweise } = await ask("/api/lieferung", { lieferung: id, zustimmung: preview.stand }, true);
      id = null;
      if (mine === turn) say([`${datei} ist geladen.`, ...hinweise].join("\n"));
    } finally {
      busy = false;
      bar.remove();
      // Nothing stays behind that nobody wants.
      if (id) await ask("/api/lieferung", { lieferung: id, verwerfen: "ja" }, true).catch(() => {});
      part.text = "";
      if (mine === turn) await part.refresh();
    }
  };
  const show = ({ tabellen }) => {
    $("hinweis").textContent = tabellen.length ? "Bevor eine Datei geladen wird, siehst du, was sie ändert. In Dateinamen steht * für beliebigen Text." : "";
    const row = (t) => {
      const end = /\.\w+$/.exec(t.datei)?.[0];
      const pick = el("input", { type: "file", hidden: true, accept: end ?? "" });
      pick.addEventListener("change", () => {
        const [file] = pick.files;
        // So that the same file can be chosen again.
        if (file) attempt(() => send(t.tabelle, file)).then(() => { pick.value = ""; });
      });
      const button = el("button", { type: "button", textContent: "Datei wählen", ariaLabel: `Datei für ${t.tabelle} wählen`, disabled: busy });
      button.addEventListener("click", () => pick.click());
      return el("tr", {}, el("th", { scope: "row" }, t.tabelle, t.ueber ? el("p", { className: "leise", textContent: t.ueber }) : ""),
        ...[t.datei, t.geaendert ?? "–"].map((c) => el("td", { className: "links", textContent: c })), el("td", { textContent: t.zeilen.toLocaleString("de-DE") }), el("td", {}, button, pick));
    };
    box.replaceChildren(tabellen.length ? el("div", { className: "rahmen" }, el("table", {},
      el("thead", {}, el("tr", {}, ...["Tabelle", "Dateiname", "Zuletzt geändert", "Zeilen", ""].map((h, i) => head(h, { className: i === 3 ? "" : "links" })))),
      el("tbody", {}, ...tabellen.map(row)))) : el("p", { textContent: "Es gibt keine Tabelle, für die du Dateien hochladen darfst." }));
  };
  part.refresh = async () => {
    if (busy) return;
    const data = await ask("/api/lieferungen", {});
    if (mine === turn && !busy && renewed(part, data)) redraw(box, () => show(data));
  };
  await part.refresh();
  if (mine !== turn) return;
  $("inhalt").replaceChildren(box);
  parts = [part];
}

/** From one look for something new to the next, in milliseconds. */
const LOOK = 3000;
/** When the server answered last. */
let answered = new Date();
let looking = false;

/** Whether somebody has marked text in `box`, perhaps to copy it. */
const marked = (box) => {
  const s = getSelection();
  return !s.isCollapsed && box.contains(s.anchorNode);
};

/** Get a part of the page anew. */
async function renew(part) {
  if (part.busy) return;
  Object.assign(part, { busy: true, error: null });
  try {
    await part.refresh();
  } catch (e) {
    // Whatever comes after the error is new.
    if (e.status) Object.assign(part, { error: e.message, text: "" });
  } finally {
    part.busy = false;
  }
}

/** Look whether anything on the page is out of date, and get only that anew. */
async function look() {
  if (looking || document.hidden || !app.zustand || document.body.className === "anmeldung") return;
  looking = true;
  try {
    const mine = turn;
    const now = parts.filter((p) => !p.busy);
    const { app: state, teile } = await ask("/api/zustand", now.map((p) => [p.kind, p.name]));
    answered = new Date();
    $("verbindung").hidden = true;
    if (mine !== turn) return;
    if (state !== app.zustand) {
      const next = await ask("/api/app");
      if (mine !== turn) return;
      app = next;
      showApp();
      const { kind, entry } = place();
      const is = JSON.stringify(entry ?? "");
      if (page !== null && is !== page) {
        // Other tiles, another title, or it is gone.
        if (kind !== "planung" || !entry || !parts.length) return attempt(open);
        page = is;
        $("titel").textContent = entry.titel;
        parts[0].take(entry);
        parts[0].text = "";
      }
    }
    await Promise.all(now.map(async (part, i) => {
      if (!teile[i] || teile[i] === part.state || marked(part.box)) return;
      await renew(part);
      // What the server refuses is tried again only after the next change.
      if (part.error) part.state = teile[i];
      if (part.error && part.kind === "bericht" && part.box === $("inhalt") && mine === turn) say(part.error, true);
    }));
  } catch (e) {
    if (e.status) return;
    $("verbindung").textContent = `Keine Verbindung zur Plattform. Die Daten sind von ${answered.toLocaleTimeString("de-DE")}.`;
    $("verbindung").hidden = false;
  } finally {
    looking = false;
  }
}
setInterval(look, LOOK);
document.addEventListener("visibilitychange", look);

addEventListener("hashchange", () => attempt(open));
attempt(start);
