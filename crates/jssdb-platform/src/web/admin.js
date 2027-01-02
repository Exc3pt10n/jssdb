"use strict";

// The pages of the administration. app.js opens them and has what all pages share.

const ADMIN = [["zustand", "Zustand"], ["nutzer", "Nutzer und Rollen"], ["sicherungen", "Sicherungen"], ["staende", "Ausgelieferte Stände"]];

/** How a command is called on the server of this project. The package for Linux has one that takes the right account and the name of the project. */
const onServer = (command) => app.paket ? `jssdb-server app ${command} ${app.paket}` : `jssdb app ${command}`;
/** Where the options of `starten` are. */
const options = () => app.paket ? `OPTIONEN in /etc/jssdb/${app.paket}.conf` : "Optionen von jssdb app starten";

/** What the page only names, because whoever takes over a session must not get at it. */
const onlyOnTheServer = () => [
  ["Wer Stände freigeben darf und was der Server annimmt", onServer("transport")],
  ["Firmenanmeldung und ihr Geheimnis", onServer("anmeldung")],
  ["Adressen und Passwörter von Quellen", onServer("quelle")],
  ["Wer Nachrichten bekommt", onServer("nachricht")],
  ["Geheimnis für die Überwachung", onServer("ueberwachung")],
  ["Sicherungen zurückholen und ausprobieren", "die Befehle unter Sicherungen"],
  ["Zertifikat, Adresse und Ordner für Sicherungen", options()],
  ["Neue Version von JSSDB", app.paket ? "./jssdb-server installieren im neuen Linux-Paket" : "das Setup oder das Linux-Paket"],
];

const plainCell = (text, className = "links") => el("td", { className, textContent: text });
const heads = (...all) => el("thead", {}, el("tr", {}, ...all.map((h) => head(h, { className: "links" }))));
const gridOf = (names, rows) => el("div", { className: "rahmen" }, el("table", {}, heads(...names), el("tbody", {}, ...rows)));
const standing = (fine, text) => el("span", { className: `stand ${fine === null ? "offen" : fine ? "gut" : "fehler"}`, textContent: text });
const quiet = (text) => el("p", { className: "leise", textContent: text });
const sized = (bytes) => `${(bytes / 2 ** 30).toLocaleString("de-DE", { maximumFractionDigits: bytes < 10 * 2 ** 30 ? 1 : 0 })} GB`;

/** One of the pages in `ADMIN`. */
async function showAdmin(name, mine) {
  const show = { zustand: adminState, nutzer: adminUsers, sicherungen: adminBackups, staende: adminShipped }[name];
  if (!show) throw new Error(`Die Seite '${name}' gibt es in der Verwaltung nicht.`);
  $("aktionen").replaceChildren(el("div", { className: "reiter" }, ...ADMIN.map(([n, label]) => {
    const link = el("a", { href: address("verwaltung", n), textContent: label });
    if (n === name) link.setAttribute("aria-current", "page");
    return link;
  })));
  const box = el("div", { className: "laeufe verwaltung" });
  const part = { kind: "verwaltung", name, box };
  part.refresh = async () => {
    const r = await ask(`/api/verwaltung/${name}`);
    if (mine === turn && renewed(part, r)) redraw(box, () => box.replaceChildren(...show(r, part)));
  };
  await part.refresh();
  if (mine !== turn) return;
  $("inhalt").replaceChildren(box);
  // Users change only here, and a table must not change below somebody's hand.
  parts = name === "nutzer" ? [] : [part];
}

function adminState(r) {
  const label = { ok: "Alles in Ordnung", warnung: "Läuft, aber etwas braucht Aufmerksamkeit", fehler: "Es gibt ein ernstes Problem" }[r.stand];
  const rooms = r.platten.map(([name, free, total]) => el("tr", {}, el("th", { scope: "row", textContent: name }),
    plainCell(`${sized(free)} frei von ${sized(total)}`),
    el("td", {}, el("meter", { min: 0, max: total, value: total - free, ariaLabel: `${name}: belegt`, title: `${Math.round((1 - free / total) * 100)} % belegt` }))));
  const facts = [["Version", r.version], ["Läuft seit", r.start], ["Gerade angemeldet", String(r.angemeldet)], ["Verbindung", r.verschluesselt ? "verschlüsselt" : "nicht verschlüsselt, nur dieser Rechner"],
    ...(r.zertifikat ? [["Zertifikat gilt bis", r.zertifikat]] : [])];
  return [
    el("section", { className: `karte lage ${r.stand}` }, el("strong", {}, el("span", { className: `stand ${{ ok: "gut", warnung: "hinweis", fehler: "fehler" }[r.stand]}`, textContent: label })),
      ...r.probleme.map(([title, text]) => el("p", {}, el("b", { textContent: `${title}: ` }), text))),
    el("dl", { className: "fakten" }, ...facts.map(([name, value]) => el("div", {}, el("dt", { textContent: name }), el("dd", { textContent: value })))),
    ...(r.neuer ? [el("p", {}, `JSSDB ${r.neuer[0]} ist da: `, el("a", { href: r.neuer[1], target: "_blank", rel: "noopener noreferrer", textContent: "Was ist neu?" }), " Eingespielt wird sie auf dem Server.")] : []),
    el("h3", { textContent: "Was JSSDB selbst prüft" }),
    gridOf(["Prüfung", "Zustand", "Zuletzt in Ordnung"], r.pruefungen.map(([name, fine, last]) => el("tr", {}, el("th", { scope: "row", textContent: name }),
      el("td", { className: "links" }, standing(fine, fine === null ? "noch nicht geprüft" : fine ? "in Ordnung" : "nicht in Ordnung")), plainCell(last ?? "–")))),
    el("h3", { textContent: "Platz auf den Platten" }),
    rooms.length ? gridOf(["Wofür", "Platz", "Belegt"], rooms) : quiet("Noch nicht gemessen."),
    el("h3", { textContent: "Nachrichten" }),
    ...(r.nachrichten.length ? r.nachrichten.map(([name, way, failed]) => el("p", {}, `${name}: ${way}`, failed ? el("span", { className: "fehler", textContent: ` ging zuletzt nicht: ${failed}` }) : ""))
      : [quiet(`Niemand bekommt eine Nachricht, wenn etwas nicht geht. Einrichten auf dem Server: ${onServer("nachricht")}`)]),
    el("details", { className: "lauf" }, el("summary", { textContent: "Was sich nur auf dem Server ändern lässt" }),
      quiet("So kommt niemand daran, der nur an ein Passwort oder eine offene Seite gelangt ist."),
      gridOf(["Was", "Womit"], onlyOnTheServer().map(([what, how]) => el("tr", {}, plainCell(what), plainCell(how))))),
  ];
}

/** A form that stays open until `work` has succeeded, which gets what was typed. Asks for the own password. Resolves to what `work` returns, or to nothing. */
async function confirmed(title, button, content, first, work) {
  const password = el("input", { type: "password", name: "passwort", autocomplete: "current-password", required: true });
  const wrong = el("p", { className: "fehler", role: "alert" });
  const send = el("button", { textContent: button });
  const cancel = el("button", { type: "button", textContent: "Abbrechen" });
  const form = el("form", { className: "verwalten" }, el("h2", { id: "verwalten_titel", textContent: title }), ...content,
    el("label", { className: "feldname" }, `Dein eigenes Passwort (${app.nutzer})`, password), wrong, el("div", { className: "knoepfe" }, send, cancel));
  let done;
  cancel.addEventListener("click", () => form.closest("dialog").close(""));
  form.addEventListener("submit", async (e) => {
    e.preventDefault();
    send.disabled = true;
    wrong.textContent = "";
    try {
      done = await work(new FormData(form));
      form.closest("dialog")?.close("ja");
    } catch (e) {
      const text = e instanceof TypeError ? "die Plattform antwortet nicht" : e.message;
      wrong.textContent = `${text[0].toUpperCase()}${text.slice(1)}.`;
      if (e.status === 401) form.closest("dialog")?.close("");
      password.value = "";
      password.focus();
    } finally {
      send.disabled = false;
    }
  });
  return await modal(form, "verwalten_titel", first ?? password) ? done : undefined;
}

/** Show a new password, which nobody can see again. */
async function showPassword({ name, passwort }) {
  const shown = el("output", { className: "neues_passwort", textContent: passwort });
  const copy = el("button", { type: "button", textContent: "Kopieren" });
  copy.addEventListener("click", () => attempt(async () => {
    await navigator.clipboard.writeText(passwort);
    copy.textContent = "Kopiert";
  }));
  const form = el("form", { method: "dialog" }, el("h2", { id: "verwalten_titel", textContent: `Passwort für ${name}` }), shown,
    el("p", { textContent: "Es wird nur jetzt gezeigt. Gib es sicher weiter, und bitte die Person, es gleich auf der Seite zu ändern." }),
    el("div", { className: "knoepfe" }, copy, el("button", { value: "ja", textContent: "Fertig" })));
  await modal(form, "verwalten_titel", copy);
}

function adminUsers(r, part) {
  const join = (roles) => roles.join(", ") || "keine";
  const send = (values) => async (typed) => ask("/api/verwaltung/nutzer", [...values, ["passwort", typed.get("passwort")], ...typed.getAll("rolle").map((v) => ["rolle", v]), ...(typed.has("name") ? [["name", typed.get("name")]] : [])], true);
  const roleBoxes = (has) => el("fieldset", {}, el("legend", { textContent: "Rollen" }), ...r.rollen.map(([name, allows]) =>
    el("label", {}, el("input", { type: "checkbox", name: "rolle", value: name, checked: has.includes(name) }), el("span", {}, el("b", { textContent: name }), el("span", { className: "leise", textContent: allows.join(" · ") })))));
  const act = (label, title, work) => {
    const b = el("button", { type: "button", textContent: label, ariaLabel: title, disabled: r.gesperrt !== null });
    b.addEventListener("click", () => attempt(async () => {
      const mine = turn;
      const done = await work();
      if (!done || mine !== turn) return;
      say("");
      if (done.passwort) await showPassword(done);
      if (mine !== turn) return;
      await part.refresh();
      say(done.says);
    }));
    return b;
  };
  const create = act("Nutzer anlegen", "Nutzer anlegen", async () => {
    const name = el("input", { name: "name", required: true, maxLength: 60, autocomplete: "off" });
    const done = await confirmed("Nutzer anlegen", "Anlegen", [el("label", { className: "feldname" }, "Name", name), roleBoxes([]), quiet("Das Passwort vergibt JSSDB und zeigt es danach einmal.")], name, send([["aktion", "anlegen"]]));
    return done && { ...done, says: `'${done.name}' ist angelegt.` };
  });
  const row = (u) => {
    const at = [["name", u.name]];
    const unknown = u.rollen.filter((n) => !r.rollen.some(([known]) => known === n));
    const buttons = u.ich ? [el("span", { className: "leise", textContent: "das bist du" })] : [
      act("Rollen", `Rollen von ${u.name} ändern`, async () => {
        const gone = unknown.length ? [quiet(`Nicht mehr im Modell: ${unknown.join(", ")}`)] : [];
        const done = await confirmed(`Rollen von ${u.name}`, "Ändern", [roleBoxes(u.rollen), ...gone, quiet("Das gilt ab dem nächsten Klick der Person.")], null, send([...at, ["aktion", "rollen"], ...u.rollen.map((v) => ["vorher", v])]));
        return done && { says: `Die Rollen von '${u.name}' sind geändert.` };
      }),
      ...(u.gibt_frei ? [] : [act("Neues Passwort", `Neues Passwort für ${u.name}`, async () => {
        const done = await confirmed(`Neues Passwort für ${u.name}`, "Vergeben", [quiet("Das alte gilt dann nicht mehr, und wer damit angemeldet ist, wird abgemeldet.")], null, send([...at, ["aktion", "passwort"]]));
        return done && { ...done, says: `'${u.name}' hat ein neues Passwort.` };
      })]),
      act("Löschen", `${u.name} löschen`, async () => {
        const done = await confirmed(`${u.name} löschen?`, "Löschen", [quiet("Die Person kommt sofort nicht mehr hinein. Ihre Planwerte und ihre Zeilen im Protokoll bleiben. Gib den Namen später niemand anderem.")], null, send([...at, ["aktion", "loeschen"]]));
        return done && { says: `'${u.name}' ist gelöscht.` };
      })];
    return el("tr", {}, el("th", { scope: "row", textContent: u.name }),
      el("td", { className: "links text" }, join(u.rollen), ...(unknown.length ? [el("p", { className: "fehler", textContent: `nicht im Modell: ${unknown.join(", ")}` })] : []), ...(u.gibt_frei ? [quiet("Darf Stände freigeben. Ein neues Passwort gibt es deshalb nur auf dem Server.")] : [])),
      el("td", { className: "links" }, el("div", { className: "knopfreihe" }, ...buttons)));
  };
  const company = (f) => f.fehler ? [el("h3", { textContent: "Firmenkonto" }), el("p", { className: "fehler", textContent: f.fehler })] : [
    el("h3", { textContent: `Firmenkonto (${f.art})` }),
    quiet("Wer sich so anmeldet, bekommt seine Rollen aus den Gruppen der Firma. Ändere sie dort. Welche Gruppe welche Rollen bekommt, steht auf dem Server in zugang/anmeldung.yaml."),
    gridOf(["Gruppe", "Rollen hier"], f.gruppen.map(([name, roles]) => el("tr", {}, el("th", { scope: "row", textContent: name }), plainCell(join(roles))))),
    el("h3", { textContent: "Wer sich schon mit dem Firmenkonto angemeldet hat" }),
    f.personen.length ? gridOf(["Name", "Rollen zuletzt"], f.personen.map(([name, roles]) => el("tr", {}, el("th", { scope: "row", textContent: name }), plainCell(join(roles))))) : quiet("Noch niemand."),
  ];
  return [
    ...(r.gesperrt ? [el("p", { textContent: `${r.gesperrt}.` })] : []),
    el("h3", { textContent: r.firma ? "Nutzer mit eigenem Passwort" : "Nutzer" }),
    gridOf(["Name", "Rollen", ""], r.nutzer.map(row)),
    el("p", {}, create),
    ...(r.firma ? company(r.firma) : []),
    el("h3", { textContent: "Was die Rollen erlauben" }),
    gridOf(["Rolle", "Erlaubt"], r.rollen.map(([name, allows]) => el("tr", {}, el("th", { scope: "row", textContent: name }), el("td", { className: "links text", textContent: allows.join("\n") || "nichts" })))),
    quiet("Rollen gehören zum Modell. Ändere sie mit AICA auf dem PC und liefere sie aus. Hier bekommen Nutzer sie nur zugeteilt."),
  ];
}

function adminBackups(r) {
  if (!r.ordner && !r.zweiter) {
    return [el("p", { className: "fehler", textContent: "Es wird nichts gesichert." }), el("p", { textContent: "Starte die Plattform auf dem Server mit --sicherungen ORDNER, am besten auch mit --zweite-sicherung ORDNER auf einem anderen Rechner." })];
  }
  const kind = (name, on, [last, problem], more) => el("tr", {}, el("th", { scope: "row", textContent: name }),
    el("td", { className: "links" }, standing(on && (last || problem) ? !problem : null, !on ? "nicht eingerichtet" : problem ? "fehlgeschlagen" : last ? "in Ordnung" : "noch keine")),
    plainCell(last && !(problem && name === "Ganze Kopie") ? last : "–"), el("td", { className: "links text" }, more, problem ? el("p", { className: "fehler", textContent: problem }) : ""));
  const first = r.kopien[0]?.[0];
  const from = r.reihe && r.zeitpunkte ? `${r.ordner}/${r.reihe}` : first && `${r.ordner}/${first}`;
  const program = app.paket ? "jssdb-server app" : "jssdb app";
  const quoted = (text) => `"${text}"`;
  return [
    gridOf(["Sicherung", "Zustand", "Letzte", "Einzelheiten"], [
      kind("Alle 10 Minuten", r.ordner !== null, r.laufend, r.zeitpunkte ? r.zeitpunkte === 1 ? "ein Zeitpunkt" : `${r.zeitpunkte.toLocaleString("de-DE")} Zeitpunkte von ${r.von} bis ${r.bis}` : ""),
      kind("Ganze Kopie", r.ordner !== null, r.taeglich, r.naechste ? `jeden Tag, die nächste am ${r.naechste}` : "jeden Tag"),
      kind("Zweites Ziel", r.zweiter !== null, r.zweite, r.zweiter ? `alle 10 Minuten nach ${r.zweiter}` : `Geht der Server verloren, sind die Sicherungen auf ihm mit weg. Einrichten: --zweite-sicherung ORDNER, ${app.paket ? options() : "beim Starten"}`),
    ]),
    ...(r.fehler ? [el("p", { className: "fehler", textContent: `Was im Ordner liegt, ist nicht zu sehen: ${r.fehler}.` })] : []),
    ...(r.ordner ? [el("h3", { textContent: "Ganze Kopien" }), quiet(`In ${r.ordner}`),
      r.kopien.length ? gridOf(["Vom", "Ordner"], r.kopien.map(([name, at]) => el("tr", {}, plainCell(at), plainCell(name)))) : quiet("Keine.")] : []),
    ...(from ? [el("h3", { textContent: "Zurückholen" }),
      el("p", { textContent: "Das geht nur auf dem Server, immer in einen neuen Ordner. Das laufende Projekt bleibt, wie es ist." }),
      el("pre", { textContent: [`${program} wiederherstellen ${quoted(from)} ${quoted(`${r.projekt}-neu`)}${r.zeitpunkte ? ` --zeitpunkt ${quoted(r.bis)}` : ""}`, `${program} probe ${quoted(from)} ${app.paket ? "/var/tmp" : "ORDNER_MIT_PLATZ"}`].join("\n") }),
      quiet("Der zweite Befehl probiert die Sicherung nur aus und löscht danach alles wieder. Mach das etwa jeden Monat.")] : []),
  ];
}

function adminShipped(r) {
  const mood = (result) => el("span", { className: `stand ${{ Fehler: "fehler", "mit Hinweisen": "hinweis" }[result] ?? "gut"}`, textContent: result });
  // Only a server that asks for releases has them.
  const asks = r.ausgeliefert.some((l) => l[6]);
  const row = ([at, version, user, result, message, area, released]) => el("tr", {}, plainCell(at), plainCell(version || "–"), plainCell(area ?? "–"), plainCell(user),
    el("td", { className: "links text" }, mood(result), message && result !== "in Ordnung" ? el("details", {}, el("summary", { textContent: "Meldung" }), el("p", { textContent: message })) : ""), ...(asks ? [plainCell(released ?? "–")] : []));
  return [
    el("h3", { textContent: "Weg auf diesen Server" }),
    el("p", { className: "text", textContent: r.weg }),
    quiet(`Wer freigeben darf und was der Server annimmt, lässt sich nur auf dem Server ändern: ${onServer("transport")}`),
    ...(app.freigabe ? [el("p", {}, el("a", { href: "#freigabe/alles", textContent: "Zur Freigabe des laufenden Stands" }))] : []),
    el("h3", { textContent: "Hierher ausgeliefert" }),
    r.ausgeliefert.length ? gridOf(["Wann", "Stand", "Umfang", "Von", "Ergebnis", ...(asks ? ["Freigegeben am"] : [])], r.ausgeliefert.map(row)) : quiet("Noch nichts."),
    ...(r.gibt_frei || r.freigaben.length ? [el("h3", { textContent: "Hier freigegeben" }),
      r.freigaben.length ? gridOf(["Wann", "Stand", "Umfang", "Von"], r.freigaben.map(([at, version, user, area]) => el("tr", {}, plainCell(at), plainCell(version || "–"), plainCell(area ?? "alles"), plainCell(user)))) : quiet("Noch nichts.")] : []),
  ];
}
