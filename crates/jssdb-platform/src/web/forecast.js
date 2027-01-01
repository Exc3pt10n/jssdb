"use strict";

// The forecast of a planning: what may come next, how well that would have fitted to known months,
// and values of `ist` that stand out. app.js opens it and has what all pages share.

/** The button above the form. Who may only look at the planning can look at the forecast, too. */
function forecastButton(at, writable) {
  const button = el("button", { type: "button", textContent: "Prognose", title: "Zeigt, was nach dem bisherigen Verlauf zu erwarten ist, und welche Ist-Werte auffallen" });
  button.addEventListener("click", () => attempt(() => showForecast(at, writable)));
  return button;
}

/** A line with the known values, one with those to come, and the two between which most lie. */
function forecastChart(f, [keys, , , , known, coming, low, high]) {
  const gap = known.map(() => "");
  // The line goes on from the last known value.
  const joined = [...known.slice(0, -1).map(() => ""), known.at(-1)];
  const lines = [["Ist", [...known, ...coming.map(() => "")]], ["Prognose", [...joined, ...coming]]];
  if (low) lines.push(["untere Grenze", [...gap, ...low]], ["obere Grenze", [...gap, ...high]]);
  const title = [f.kennzahl, ...keys].join(" · ");
  return chart("linien", "prognose", {
    zeilen: [""], spalte: "Zeitraum", werte: [...f.bisher, ...f.kommend], kennzahlen: [title], achsen: [0], hierarchie: null, struktur: false, uebrige: null,
    daten: lines.map(([name, cells]) => [[name], cells, false]),
  });
}

/** What the test says about everything together. */
function forecastTest({ test }) {
  if (!test) return "Für einen Test reichen die Ist-Werte noch nicht, deshalb gibt es keine Spanne.";
  return `Im Test an bekannten Werten lag die Prognose um ${test[0]} daneben, der Vorjahreswert um ${test[1]}.`;
}

async function showForecast(at, writable) {
  const mine = turn;
  let until = null;
  const body = el("div", { className: "prognose" });
  const title = el("h2", { id: "prognose_titel", textContent: "Prognose", tabIndex: -1 });
  const take = el("button", { value: "ja", textContent: "In die Planung übernehmen" });
  const form = el("form", { method: "dialog" }, title, body,
    el("div", { className: "knoepfe" }, ...(writable ? [take] : []), el("button", { value: "", textContent: writable ? "Abbrechen" : "Schließen" })));
  const values = el("select", { name: "wert" }, ...[["mitte", "den erwarteten Wert"], ["unten", "die untere Grenze"], ["oben", "die obere Grenze"]].map(([value, textContent]) => el("option", { value, textContent })));
  const past = el("input", { type: "checkbox" });
  let f;
  const draw = () => {
    const choice = el("select", {}, ...f.moeglich.map((m) => el("option", { value: m, textContent: m, selected: m === f.bis })));
    choice.addEventListener("change", () => attempt(async () => {
      until = choice.value;
      await load();
    }).then(() => body.querySelector("select")?.focus()));
    const picture = el("div", {});
    const rows = f.reihen.map((r) => {
      const [keys, method, test, sum] = r;
      const show = el("button", { type: "button", className: "reihe_zeigen", textContent: keys.join(" · ") || "Alles", title: "Den Verlauf zeigen" });
      const line = el("tr", {}, el("th", { scope: "row" }, show), ...[method, test?.[0] ?? "ungeprüft", test?.[1] ?? "", sum].map((t) => el("td", { textContent: t })));
      line.show = () => {
        picture.replaceChildren(forecastChart(f, r));
        rows.forEach((other) => other.classList.toggle("gewaehlt", other === line));
        rows.forEach((other) => other.querySelector("button").setAttribute("aria-pressed", String(other === line)));
      };
      show.addEventListener("click", line.show);
      return line;
    });
    const table = (heads, lines) => el("div", { className: "liste" }, el("table", {}, el("thead", {}, el("tr", {}, ...heads.map((h, i) => head(h, i ? {} : { className: "links" })))), el("tbody", {}, ...lines)));
    const series = f.merkmale.join(" · ") || "Reihe";
    const span = f.kommend.length > 1 ? `${f.kommend[0]} bis ${f.kommend.at(-1)}` : f.kommend[0];
    const strange = f.auffaellig.map(([keys, time, value, usual]) => el("tr", {}, rowHead(keys.join(" · ") || "Alles"), ...[time, value, usual].map((t) => el("td", { textContent: t }))));
    body.replaceChildren(
      el("p", {}, `${f.kennzahl}, ${span}. `, el("label", { className: "bis" }, "Ist-Werte zählen bis ", choice)),
      ...(f.hinweis ? [el("p", { textContent: f.hinweis })] : []),
      el("p", { textContent: f.anzahl ? forecastTest(f) : "Keine Reihe hat genug Werte für eine Prognose." }),
      ...(f.ohne ? [el("p", { className: "leise", textContent: f.ohne })] : []),
      picture,
      ...(rows.length ? [table([series, "Verfahren", "Fehler im Test", "Fehler Vorjahr", `Summe ${span}`], rows)] : []),
      ...(f.anzahl > rows.length ? [el("p", { className: "leise", textContent: `Zu sehen sind die ${rows.length} größten von ${f.anzahl} Reihen. Übernommen werden alle.` })] : []),
      el("h3", { textContent: f.auffaellige ? `Auffällige Ist-Werte (${f.auffaellige})` : "Keine auffälligen Ist-Werte" }),
      ...(strange.length ? [el("p", { className: "leise", textContent: "Die Prognose wiederholt sie nicht als Vorjahreswert. Ist einer falsch, lass ihn in der Quelle berichtigen." }), table([series, "Zeitraum", "Ist", "üblich wären etwa"], strange)] : []),
      ...(writable && f.anzahl ? [el("p", { className: "wahl" }, el("label", {}, "Übernommen wird ", values),
        ...(f.vergangen.length ? [el("label", {}, past, ` Auch ${f.vergangen.length > 1 ? `${f.vergangen[0]} bis ${f.vergangen.at(-1)}` : f.vergangen[0]} mit dem Ist füllen`)] : []))] : []));
    take.disabled = !f.anzahl;
    rows[0]?.show();
  };
  const load = async () => {
    f = await ask("/api/prognose", { name: at.name, ...(until ? { bis: until } : {}) });
    draw();
  };
  await load();
  if (mine !== turn) return;
  if (!await modal(form, "prognose_titel", title)) return;
  change(at, "/api/prognose", { gesehen: f.stand, wert: values.value, ...(until ? { bis: until } : {}), ...(past.checked ? { ist: "ja" } : {}) });
}
