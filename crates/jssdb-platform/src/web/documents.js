"use strict";

// The single rows behind a number of a report, and what somebody chose for a page kept under a name.

const LIGHTS = { g: ["gruen", "grün"], y: ["gelb", "gelb"], r: ["rot", "rot"], gruen: ["gruen", "grün"], gelb: ["gelb", "gelb"], rot: ["rot", "rot"] };

/** The mark beside a number that is good or bad. Each colour has its own shape, and its name for those who do not see it. */
function light(colour) {
  const [className, label] = LIGHTS[colour] ?? [];
  if (!className) return "";
  const mark = el("span", { className: `ampel ${className}`, title: label, ariaLabel: label });
  mark.setAttribute("role", "img");
  return mark;
}

/** What the lights of an answer mean, one line for each figure. */
const limits = (r) => (r.ampeln.length ? [el("p", { className: "leise grenzen", textContent: r.ampeln.map(([of, text]) => `${of}: ${text}`).join("\n") })] : []);

/** Let the cells of `table` be opened, by a click, or with the arrows and Enter. `cells` are pairs of a cell and what it opens. */
function openable(table, cells, open) {
  const places = new Map(cells);
  if (!places.size) return;
  const body = table.tBodies[0];
  let now = cells[0][0];
  now.tabIndex = 0;
  const go = (to) => {
    now.tabIndex = -1;
    now = to;
    now.tabIndex = 0;
    now.focus();
  };
  /** The next cell that can be opened, in steps of lines and columns. */
  const next = (down, right) => {
    let [line, at] = [now.parentElement, now.cellIndex];
    for (;;) {
      if (down) line = down > 0 ? line.nextElementSibling : line.previousElementSibling;
      at += right;
      const cell = line?.cells[at];
      if (!cell) return null;
      if (places.has(cell) && !line.hidden) return cell;
    }
  };
  body.addEventListener("click", (e) => {
    const cell = e.target.closest("td");
    // Whoever marks a number wants to copy it.
    if (places.has(cell) && getSelection().isCollapsed) open(...places.get(cell));
  });
  body.addEventListener("keydown", (e) => {
    if (!places.has(e.target)) return;
    now = e.target;
    const step = { ArrowDown: [1, 0], ArrowUp: [-1, 0], ArrowRight: [0, 1], ArrowLeft: [0, -1] }[e.key];
    if (!step && e.key !== "Enter") return;
    e.preventDefault();
    if (!step) return open(...places.get(now));
    const to = next(...step);
    if (to) go(to);
  });
  for (const [cell] of cells) cell.classList.add("offen");
}

/** Show the rows behind a cell of a report, over the page. */
async function showDocuments(name, chosen, r, line, cell) {
  const mine = turn;
  const asked = [["name", name], ...chosen, ["beleg_zeile", line], ["beleg_spalte", cell], ["beleg_stand", r.zustand]];
  const d = await ask("/api/belege", asked);
  if (mine !== turn) return;
  const count = (n) => n.toLocaleString("de-DE");
  const table = el("table", {},
    el("thead", {}, el("tr", {}, ...d.merkmale.map((m) => head(m, { className: "links" })), ...d.kennzahlen.map((k) => head(k)))),
    el("tbody", {}, ...d.daten.map(([keys, cells]) => el("tr", {}, ...keys.map(rowHead), ...cells.map((c) => el("td", { textContent: c }))))));
  if (d.summen.some(Boolean)) {
    table.append(el("tfoot", {}, el("tr", { className: "summe" }, el("th", { scope: "row", colSpan: d.merkmale.length, textContent: d.anzahl > d.daten.length ? `Summe aller ${count(d.anzahl)} Belege` : "Summe" }), ...d.summen.map((c) => el("td", { textContent: c })))));
  }
  const close = el("button", { value: "", textContent: "Schließen" });
  const save = (format, label) => saver(label, "/api/belege_datei", [...asked, ["format", format]], `${name}-belege.${format}`, () => close.click());
  const some = d.daten.length < d.anzahl ? `Zu sehen sind die ersten ${count(d.daten.length)} von ${count(d.anzahl)} Belegen. ${d.anzahl > 100_000 ? "Die Dateien enthalten die ersten 100.000." : "Alle stehen in der Excel- und der CSV-Datei."}` : d.anzahl === 1 ? "1 Beleg" : `${count(d.anzahl)} Belege`;
  await modal(el("form", { method: "dialog", className: "belege" },
    el("h2", { id: "belege_titel", textContent: "Belege" }),
    el("p", { textContent: d.zu.join(" · ") }),
    ...d.hinweise.map((t) => el("p", { className: "leise", textContent: t })),
    el("p", { className: "leise", textContent: some }),
    el("div", { className: "liste" }, table),
    el("div", { className: "knoepfe" }, close, save("xlsx", "Als Excel-Datei"), save("csv", "Als CSV-Datei"))), "belege_titel", close);
}

/** The view that was opened last, by page, so that whoever goes on from there can keep its name. */
const openedViews = new Map();

const viewAddress = ([kind, page, , choice]) => address(kind, page, new URLSearchParams(choice).toString());

/** A field to keep what is `chosen` for a page under a name, or to forget it. */
function keeper(kind, page, chosen) {
  const box = el("span", { className: "ansicht" });
  const at = address(kind, page);
  const show = () => {
    const own = app.ansichten.filter(([k, p]) => k === kind && p === page);
    const now = own.find(([, , , choice]) => new URLSearchParams(choice).toString() === chosen.toString());
    if (now) openedViews.set(at, now[2]);
    const names = el("datalist", { id: "ansichten_namen" }, ...own.map(([, , name]) => el("option", { value: name })));
    const field = el("input", { required: true, maxLength: 80, placeholder: "Name der Ansicht", ariaLabel: "Name der Ansicht", autocomplete: "off", value: openedViews.get(at) ?? "" });
    field.setAttribute("list", names.id);
    const send = el("button", {});
    const label = () => { send.textContent = own.some(([, , name]) => name === field.value.trim()) ? "Ansicht überschreiben" : "Ansicht speichern"; };
    field.addEventListener("input", label);
    label();
    const change = (work, text) => attempt(async () => {
      await work();
      app = await ask("/api/app");
      showApp();
      if (!box.isConnected) return;
      show();
      say(text);
    });
    const form = el("form", {}, field, names, send);
    form.addEventListener("submit", (e) => {
      e.preventDefault();
      const name = field.value.trim();
      change(async () => {
        await ask("/api/ansicht", [["art", kind], ["seite", page], ["ansicht", name], ...chosen], true);
        openedViews.set(at, name);
      }, `Die Ansicht „${name}“ ist gespeichert. Sie steht im Menü unter „Meine Ansichten“, nur für dich.`);
    });
    const forget = el("button", { type: "button", textContent: "Ansicht löschen" });
    forget.addEventListener("click", () => change(async () => {
      await ask("/api/ansicht_loeschen", { art: kind, seite: page, ansicht: now[2] }, true);
      openedViews.delete(at);
    }, `Die Ansicht „${now[2]}“ ist gelöscht. Am Bericht ändert das nichts.`));
    // What is saved as it is needs no button to save it once more.
    box.replaceChildren(...(now ? [el("span", { textContent: `Ansicht „${now[2]}“` }), forget] : [form]));
  };
  show();
  return box;
}
