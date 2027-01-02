"use strict";

// The pages of the administration. app.js opens them and has what all pages share.

const ADMIN = [["zustand", "Zustand"], ["nutzer", "Nutzer und Rollen"], ["quellen", "Quellen"], ["nachrichten", "Nachrichten"], ["sicherungen", "Sicherungen"], ["staende", "Ausgelieferte Stände"]];

/** How a command is called on the server of this project. The package for Linux has one that takes the right account and the name of the project. */
const onServer = (command) => app.paket ? `jssdb-server app ${command} ${app.paket}` : `jssdb app ${command}`;
/** Where the options of `starten` are. */
const options = () => app.paket ? `OPTIONEN in /etc/jssdb/${app.paket}.conf` : "Optionen von jssdb app starten";

/** What the page only names, because whoever takes over a session must not get at it. */
const onlyOnTheServer = () => [
  ["Wer Stände freigeben darf und was der Server annimmt", onServer("transport")],
  ["Firmenanmeldung und ihr Geheimnis", onServer("anmeldung")],
  ["Adressen von Quellen über ODBC, etwa SQL Server oder SAP HANA", onServer("quelle")],
  ["Geheimnis für die Überwachung", onServer("ueberwachung")],
  ["Sicherungen zurückholen und ausprobieren", "die Befehle unter Sicherungen"],
  ["Zertifikat, Adresse und Ordner für Sicherungen", options()],
  ...(app.paket ? [["Ob neue Versionen aus dem Browser kommen dürfen", "jssdb-server update-im-browser an oder aus"], ["Zurück zur vorigen Version", "jssdb-server zurueck"]]
    : [["Neue Version von JSSDB", "das Setup oder das Linux-Paket"]]),
];

const plainCell = (text, className = "links") => el("td", { className, textContent: text });
const heads = (...all) => el("thead", {}, el("tr", {}, ...all.map((h) => head(h, { className: "links" }))));
const gridOf = (names, rows) => el("div", { className: "rahmen" }, el("table", {}, heads(...names), el("tbody", {}, ...rows)));
const standing = (fine, text) => el("span", { className: `stand ${fine === null ? "offen" : fine ? "gut" : "fehler"}`, textContent: text });
const quiet = (text) => el("p", { className: "leise", textContent: text });
const sized = (bytes) => `${(bytes / 2 ** 30).toLocaleString("de-DE", { maximumFractionDigits: bytes < 10 * 2 ** 30 ? 1 : 0 })} GB`;

/** One of the pages in `ADMIN`. Behind that of the users, what `person` may see and do. */
async function showAdmin(name, mine, person) {
  const show = { zustand: adminState, nutzer: adminUsers, quellen: adminSources, nachrichten: adminMessages, sicherungen: adminBackups, staende: adminShipped }[name];
  if (!show) throw new Error(`Die Seite '${name}' gibt es in der Verwaltung nicht.`);
  $("aktionen").replaceChildren(el("div", { className: "reiter" }, ...ADMIN.map(([n, label]) => {
    const link = el("a", { href: address("verwaltung", n), textContent: label });
    if (n === name) link.setAttribute("aria-current", "page");
    return link;
  })));
  const box = el("div", { className: "laeufe verwaltung" });
  if (name === "nutzer" && person) {
    const r = await ask("/api/verwaltung/rechte", { name: person });
    if (mine === turn) $("inhalt").replaceChildren(el("div", { className: "laeufe verwaltung" }, ...adminRights(r)));
    return;
  }
  const part = { kind: "verwaltung", name, box };
  part.refresh = async () => {
    const r = await ask(`/api/verwaltung/${name}`);
    if (mine === turn && renewed(part, r)) redraw(box, () => box.replaceChildren(...show(r, part)));
  };
  await part.refresh();
  if (mine !== turn) return;
  $("inhalt").replaceChildren(box);
  // These change only here, and a table must not change below somebody's hand.
  parts = ["nutzer", "quellen", "nachrichten"].includes(name) ? [] : [part];
}

/** What there is to say and do about a new version of the program. */
function updating(r, part) {
  const u = r.update;
  const news = r.neuer ? [`JSSDB ${r.neuer[0]} ist da: `, el("a", { href: r.neuer[1], target: "_blank", rel: "noopener noreferrer", textContent: "Was ist neu?" })] : [];
  const busy = ["angefordert", "laeuft"].includes(u?.zustand);
  const out = [];
  if (busy) {
    out.push(el("section", { className: "karte" }, el("strong", { textContent: u.zustand === "laeuft" ? `Ein Update läuft seit ${u.zeit}.` : "Ein Update ist angefordert." }),
      el("p", { textContent: "JSSDB holt die neue Version, sichert alle Projekte und startet neu. Währenddessen ist die Seite für ein paar Minuten nicht erreichbar. Danach melden sich alle neu an." })));
  } else if (u?.zustand) {
    out.push(el("p", {}, standing(u.zustand === "fertig", `Letztes Update, ${u.zeit}: `), el("span", { className: u.zustand === "fertig" ? "text" : "text fehler", textContent: u.text })));
  }
  if (!news.length || busy) return out;
  if (!u?.erlaubt) {
    return [...out, el("p", {}, ...news, u ? " Eingespielt wird sie auf dem Server. Soll das auch hier gehen, erlaubt es root dort mit: jssdb-server update-im-browser an" : " Eingespielt wird sie auf dem Server.")];
  }
  const start = actor(part, app.firma)("Update einspielen", "Update einspielen", () => confirmed("Update einspielen", "Einspielen", [
    el("p", { textContent: "Eingespielt wird die neueste veröffentlichte Version. Vorher wird jedes Projekt auf diesem Server gesichert. Startet eines danach nicht, kommt die jetzige Version von selbst zurück." }),
    quiet("Alle Projekte auf diesem Server sind ein paar Minuten nicht erreichbar. Sag den Leuten vorher Bescheid."),
  ], null, (typed) => ask("/api/verwaltung/update", [["passwort", typed.get("passwort")]], true)));
  return [...out, el("p", {}, ...news), el("p", {}, start)];
}

function adminState(r, part) {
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
    ...updating(r, part),
    el("h3", { textContent: "Was JSSDB selbst prüft" }),
    gridOf(["Prüfung", "Zustand", "Zuletzt in Ordnung"], r.pruefungen.map(([name, fine, last]) => el("tr", {}, el("th", { scope: "row", textContent: name }),
      el("td", { className: "links" }, standing(fine, fine === null ? "noch nicht geprüft" : fine ? "in Ordnung" : "nicht in Ordnung")), plainCell(last ?? "–")))),
    el("h3", { textContent: "Platz auf den Platten" }),
    rooms.length ? gridOf(["Wofür", "Platz", "Belegt"], rooms) : quiet("Noch nicht gemessen."),
    el("h3", { textContent: "Nachrichten" }),
    ...(r.nachrichten.length ? r.nachrichten.map(([name, way, failed]) => el("p", {}, `${name}: ${way}`, failed ? el("span", { className: "fehler", textContent: ` ging zuletzt nicht: ${failed}` }) : ""))
      : [quiet("Niemand bekommt eine Nachricht, wenn etwas nicht geht. Das richtest du unter Nachrichten ein.")]),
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

/** Makes buttons that do `work` and then show the page anew. What it returns has `meldung`, or is nothing if somebody has changed their mind. */
const actor = (part, blocked) => (label, title, work) => {
  const b = el("button", { type: "button", textContent: label, ariaLabel: title, disabled: Boolean(blocked) });
  b.addEventListener("click", () => attempt(async () => {
    const mine = turn;
    const done = await work();
    if (!done || mine !== turn) return;
    say("");
    await part.refresh();
    say(done.meldung);
  }));
  return b;
};

const field = (label, name, more = {}, hint = "") => el("label", { className: "feldname" }, label, el(more.rows ? "textarea" : "input", { name, autocomplete: "off", spellcheck: false, ...more }), ...(hint ? [el("span", { className: "leise", textContent: hint })] : []));
/** A secret. Browsers must neither fill in the password of this page nor remember this one for it. */
const secretField = (label, more = {}, hint = "") => field(label, "geheimnis", { type: "password", autocomplete: "new-password", ...more }, hint);
const tick = (label, name, checked = false) => el("label", {}, el("input", { type: "checkbox", name, value: "ja", checked }), label);
const encryption = (open) => el("details", { open: open.offen || open.zertifikat }, el("summary", { textContent: "Verschlüsselung" }),
  field("Zertifikat eurer eigenen Zertifizierungsstelle (PEM)", "zertifikat", { rows: 3, placeholder: "-----BEGIN CERTIFICATE-----" }, open.zertifikat ? "Bisher ist eines hinterlegt. Füg es noch einmal ein, sonst gilt danach keines." : "Nur nötig, wenn der Server kein allgemein bekanntes Zertifikat hat."),
  tick("Ohne Verschlüsselung. Andere im Netz können dann mitlesen.", "offen", open.offen));

/** Send a form of the administration. `fixed` are what was not typed. */
const sending = (page, fixed) => (typed) => ask(`/api/verwaltung/${page}`, [...fixed, ...typed], true);

const SOURCES = ["postgresql://NUTZER@SERVER:5432/DATENBANK", "influxdb:https://SERVER:8086/DATENBANK", "rest:https://SERVER/PFAD", "odata:https://NUTZER@SERVER:44300/sap/opu/odata/SAP/DIENST_SRV?sap-client=100",
  "s3://SCHLUESSEL@SERVER/BUCKET", "azure://KONTO@KONTO.blob.core.windows.net/CONTAINER", "kafka://NUTZER@SERVER:9092", "mqtt://NUTZER@SERVER:8883"];

function adminSources(r, part) {
  const act = actor(part, r.gesperrt);
  const form = (q, name = "") => () => {
    const named = field("Name im Modell", "name", { required: true, value: name, readOnly: name !== "", pattern: "[a-z][a-z0-9_]*", title: "Kleinbuchstaben, Ziffern und _, zuerst ein Buchstabe" });
    const where = field("Adresse, ohne Passwort", "adresse", { required: true, value: q?.adresse ?? "" });
    const rest = el("fieldset", {}, el("legend", { textContent: "Nur für REST" }),
      field("Anmeldung", "anmeldung", { value: q?.anmeldung ?? "" }, "bearer, kopfzeile NAME, parameter NAME oder oauth https://ADRESSE. Leer heißt Nutzer und Passwort."), tick("Darf senden. Nur nötig für Abfragen mit POST, etwa GraphQL.", "senden", q?.senden));
    const input = where.querySelector("input");
    const show = () => { rest.hidden = rest.disabled = !input.value.trim().startsWith("rest:"); };
    input.addEventListener("input", show);
    show();
    return confirmed(q ? `Quelle ${name} ändern` : "Quelle einrichten", "Ausprobieren und speichern", [named, where,
      el("details", {}, el("summary", { textContent: "Beispiele für Adressen" }), el("pre", { textContent: SOURCES.join("\n") }), quiet(`SQL Server, SAP HANA, Oracle und andere über ODBC richtest du auf dem Server ein: ${onServer("quelle")}`)),
      secretField("Passwort oder Geheimnis der Quelle", {}, q?.geheimnis ? "Gib es noch einmal ein. Das bisherige geht nie an eine geänderte Adresse." : "Leer, wenn die Quelle keines braucht."), encryption(q ?? {}), rest,
      quiet("Gespeichert wird erst, wenn die Quelle antwortet.")], name ? input : named.querySelector("input"), sending("quellen", [["aktion", "einrichten"], ["gesehen", q?.gesehen ?? ""]]));
  };
  const row = (q) => {
    const fixed = (action) => [["name", q.name], ["aktion", action], ["gesehen", q.gesehen]];
    return el("tr", {}, el("th", { scope: "row", textContent: q.name }), el("td", { className: "links text" }, q.gezeigt, quiet(q.geheimnis ? "mit Passwort" : "ohne Passwort")),
      plainCell(q.tabellen.join(", ") || "keine", "links text"),
      el("td", { className: "links" }, el("div", { className: "knopfreihe" },
        act("Testen", `${q.name} testen`, () => confirmed(`${q.name} testen`, "Testen", [quiet("JSSDB meldet sich bei der Quelle an. Geladen wird nichts.")], null, sending("quellen", fixed("testen")))),
        act("Neues Passwort", `Neues Passwort für ${q.name}`, () => {
          const secret = secretField("Neues Passwort oder Geheimnis der Quelle", { required: true });
          return confirmed(`Neues Passwort für ${q.name}`, "Ausprobieren und speichern", [quiet(`Für ${q.gezeigt}`), secret], secret.querySelector("input"), sending("quellen", fixed("passwort")));
        }),
        ...(q.nur_server ? [] : [act("Ändern", `${q.name} ändern`, form(q, q.name))]),
        act("Löschen", `${q.name} löschen`, () => confirmed(`${q.name} löschen?`, "Löschen", [quiet(`Geladene Daten bleiben.${q.tabellen.length ? ` Aber jeder Lauf scheitert dann, weil diese Tabellen daraus laden: ${q.tabellen.join(", ")}` : ""}`)], null, sending("quellen", fixed("loeschen")))))));
  };
  return [
    ...(r.gesperrt ? [el("p", { textContent: `${r.gesperrt}.` })] : []),
    ...r.fehlen.map(([name, tables]) => el("section", { className: "karte" }, el("strong", { textContent: `Die Quelle '${name}' fehlt auf diesem Server.` }),
      el("p", { textContent: `Ohne sie scheitert jeder Lauf. Gebraucht wird sie für ${tables.join(", ")}.` }), act("Einrichten", `${name} einrichten`, form(null, name)))),
    r.quellen.length ? gridOf(["Name", "Adresse", "Tabellen", ""], r.quellen.map(row)) : quiet("Noch ist keine Quelle eingerichtet."),
    el("p", {}, act("Quelle einrichten", "Quelle einrichten", form(null))),
    quiet("Passwörter zeigt JSSDB nirgends, auch hier nicht. Welche Daten es aus einer Quelle holt, steht im Modell. Das änderst du mit AICA auf dem PC."),
  ];
}

function adminMessages(r, part) {
  const act = actor(part, r.gesperrt);
  const receivers = (value) => field("An, mehrere mit Komma", "an", { required: true, value });
  const form = (w, teams) => () => {
    const named = field("Name", "name", { required: true, value: w?.name ?? "", readOnly: Boolean(w), pattern: "[a-z][a-z0-9_]*", title: "Kleinbuchstaben, Ziffern und _, zuerst ein Buchstabe" }, w ? "" : "Zum Beispiel it oder betrieb.");
    const m = w?.mail;
    const content = teams ? [named, secretField("Adresse des Webhooks", { required: true }, "Du bekommst sie in Teams, wenn du für den Kanal einen Workflow anlegst, der Webhooks annimmt. Wer sie kennt, kann in den Kanal schreiben, deshalb zeigt JSSDB sie nicht mehr an.")]
      : [named, field("Mailserver", "adresse", { required: true, value: m?.adresse ?? "", placeholder: "smtp://NUTZER@SERVER:587" }, "Mit smtps:// für Port 465. Ohne NUTZER@, wenn der Server keine Anmeldung will."), secretField("Passwort am Mailserver"),
        field("Von", "von", { required: true, value: m?.von ?? "" }), receivers(m?.an ?? ""), encryption(m ?? {})];
    return confirmed(w ? `Nachrichten ${w.name} ändern` : teams ? "Kanal in Teams einrichten" : "Mail einrichten", "Probe schicken und speichern", [...content, quiet("Gespeichert wird erst, wenn die Probe abgeschickt ist.")],
      (w ? content[1] : named).querySelector("input"), sending("nachrichten", [["aktion", "einrichten"], ["art", teams ? "teams" : "mail"], ["gesehen", w?.gesehen ?? ""]]));
  };
  const row = (w) => {
    const fixed = (action) => [["name", w.name], ["aktion", action], ["gesehen", w.gesehen]];
    return el("tr", {}, el("th", { scope: "row", textContent: w.name }), el("td", { className: "links text" }, w.gezeigt, w.fehler ? el("p", { className: "fehler", textContent: `ging zuletzt nicht: ${w.fehler}` }) : ""),
      el("td", { className: "links" }, el("div", { className: "knopfreihe" },
        act("Probe", `Probe an ${w.name}`, () => confirmed(`Probe an ${w.name}`, "Schicken", [], null, sending("nachrichten", fixed("testen")))),
        ...(w.mail ? [act("Empfänger", `Empfänger von ${w.name}`, () => {
          const to = receivers(w.mail.an);
          return confirmed(`Empfänger von ${w.name}`, "Probe schicken und speichern", [to], to.querySelector("input"), sending("nachrichten", fixed("empfaenger")));
        })] : []),
        act("Ändern", `${w.name} ändern`, form(w, !w.mail)),
        act("Löschen", `${w.name} löschen`, () => confirmed(`${w.name} löschen?`, "Löschen", [quiet("Dort kommt dann keine Nachricht mehr an. Das erfährt, wer sie bisher bekam.")], null, sending("nachrichten", fixed("loeschen")))))));
  };
  return [
    ...(r.gesperrt ? [el("p", { textContent: `${r.gesperrt}.` })] : []),
    quiet("Hier meldet sich JSSDB, wenn Daten nicht wie geplant laden, eine Sicherung fehlt, die Platte voll wird oder das Zertifikat abläuft."),
    r.wege.length ? gridOf(["Name", "Wohin", ""], r.wege.map(row)) : el("p", { className: "fehler", textContent: "Noch bekommt niemand eine Nachricht, wenn etwas nicht geht." }),
    el("p", { className: "knopfreihe" }, act("Mail einrichten", "Mail einrichten", form(null, false)), act("Kanal in Teams einrichten", "Kanal in Teams einrichten", form(null, true))),
  ];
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

const personLink = (name) => el("a", { href: address("verwaltung", "nutzer", name), textContent: name, title: `Was ${name} sehen und ändern darf` });

/** What one person may see and do, and through which role. */
function adminRights(r) {
  const rows = new Map(r.rollen.map((role) => [role.name, role.zeilen]));
  const notes = (...all) => el("td", { className: "links text", textContent: all.join("\n") || "–" });
  const named = (title, name) => el("th", { scope: "row" }, title, ...(title === name ? [] : [quiet(name)]));
  /** Which rows, one line for each role that gives them. */
  const reach = ({ zeilen, durch }) => el("td", { className: "links text" }, ...(zeilen === "keine" ? ["nein"] : [
    el("b", { textContent: { alle: "alle Zeilen", teil: "nur ein Teil der Zeilen", leer: "keine Zeile" }[zeilen] }),
    ...durch.map((role) => quiet(`${rows.get(role).join(" und ") || "alle Zeilen"} (Rolle ${role})`))]));
  const extra = (role) => r.alles && role.name !== "alles" && !role.fehlt;
  const roles = r.rollen.map((role) => el("tr", {}, el("th", { scope: "row", textContent: role.name }),
    ...(r.firma ? [plainCell(role.gruppen.join(" oder ") || "keiner mehr", "links text")] : []),
    el("td", { className: "links text" }, role.fehlt ? el("span", { className: "fehler", textContent: "Steht nicht im Modell und erlaubt deshalb nichts" }) : role.name === "alles" ? "alles" : extra(role) ? "ändert nichts, weil die Rolle alles schon alles erlaubt" : role.zeilen.join("\n") || "alle Zeilen"),
    plainCell(role.verborgen ?? "–", "links text")));
  const out = [
    el("p", {}, el("a", { href: address("verwaltung", "nutzer"), textContent: "Zurück zu allen Nutzern" })),
    el("h3", { textContent: `Was ${r.name} darf` }),
    ...(r.firma ? [quiet("Meldet sich mit dem Firmenkonto an. Gezeigt sind die Rollen von der letzten Anmeldung. Hat sich an den Gruppen seitdem etwas geändert, gilt das.")] : []),
    r.rollen.length ? gridOf(["Rolle", ...(r.firma ? ["Aus der Gruppe"] : []), "Zeigt diese Zeilen", "Verbirgt"], roles) : quiet("Hat keine Rolle und darf deshalb nichts."),
  ];
  if (r.alles) {
    return [...out, el("p", { textContent: "Die Rolle alles erlaubt alles: jeden Bericht und jede Planung mit allen Zeilen und Kennzahlen, Daten laden und die Verwaltung sehen." }),
      el("p", { textContent: r.aber ? `${r.aber}.` : "Auch Nutzer verwalten und Modelle ausliefern." }),
      ...(r.abgeschaltet.length ? [el("p", { textContent: `Im Modell abgeschaltet und für niemanden zu sehen: ${r.abgeschaltet.join(", ")}.` })] : []),
      ...(r.gibt_frei ? [el("p", { textContent: "Darf außerdem Stände freigeben." })] : [])];
  }
  return [...out,
    ...(r.rollen.length > 1 ? [quiet("Mehrere Rollen ergänzen sich: Eine Zeile ist zu sehen, sobald eine der Rollen sie erlaubt.")] : []),
    el("h3", { textContent: "Berichte" }),
    r.berichte.length ? gridOf(["Bericht", "Sieht", "Verborgene Kennzahlen"], r.berichte.map((b) => el("tr", {}, named(b.titel, b.name), reach(b.sehen), notes(...b.verborgen)))) : quiet("Keine."),
    el("h3", { textContent: "Planungen" }),
    r.planungen.length ? gridOf(["Planung", "Sieht", "Ändert", "Außerdem"], r.planungen.map((p) => el("tr", {}, named(p.titel, p.name), reach(p.sehen), reach(p.aendern), notes(...p.mehr)))) : quiet("Keine."),
    ...(r.uebersichten.length ? [el("h3", { textContent: "Übersichten" }), quiet("Eine Kachel ist zu sehen, wenn ihr Bericht zu sehen ist."),
      gridOf(["Übersicht", "Sieht"], r.uebersichten.map(([name, title, seen, all]) => el("tr", {}, named(title, name), plainCell(seen === "0" ? "nichts" : seen === all ? "alle Kacheln" : `${seen} von ${all} Kacheln`))))] : []),
    el("h3", { textContent: "Was sonst noch geht" }),
    gridOf(["Was", "Darf", "Warum"], r.sonst.map(([what, may, why]) => el("tr", {}, el("th", { scope: "row", textContent: what }), plainCell(may ? "ja" : "nein"), notes(why)))),
    ...(r.nicht.length ? [el("h3", { textContent: "Nicht zu sehen" }),
      gridOf(["Was", "Warum nicht"], r.nicht.map(([kind, title, name, why]) => el("tr", {}, named(`${kind} ${title}`, name), notes(why))))] : []),
    quiet("Es gilt das Modell, das gerade läuft, mit den Daten von heute. Rollen änderst du mit AICA auf dem PC und lieferst sie aus."),
  ];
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
    return el("tr", {}, el("th", { scope: "row" }, personLink(u.name)),
      el("td", { className: "links text" }, join(u.rollen), ...(unknown.length ? [el("p", { className: "fehler", textContent: `nicht im Modell: ${unknown.join(", ")}` })] : []), ...(u.gibt_frei ? [quiet("Darf Stände freigeben. Ein neues Passwort gibt es deshalb nur auf dem Server.")] : [])),
      el("td", { className: "links" }, el("div", { className: "knopfreihe" }, ...buttons)));
  };
  const company = (f) => f.fehler ? [el("h3", { textContent: "Firmenkonto" }), el("p", { className: "fehler", textContent: f.fehler })] : [
    el("h3", { textContent: `Firmenkonto (${f.art})` }),
    quiet("Wer sich so anmeldet, bekommt seine Rollen aus den Gruppen der Firma. Ändere sie dort. Welche Gruppe welche Rollen bekommt, steht auf dem Server in zugang/anmeldung.yaml."),
    gridOf(["Gruppe", "Rollen hier"], f.gruppen.map(([name, roles]) => el("tr", {}, el("th", { scope: "row", textContent: name }), plainCell(join(roles))))),
    el("h3", { textContent: "Wer sich schon mit dem Firmenkonto angemeldet hat" }),
    f.personen.length ? gridOf(["Name", "Rollen zuletzt"], f.personen.map(([name, roles]) => el("tr", {}, el("th", { scope: "row" }, personLink(name)), plainCell(join(roles))))) : quiet("Noch niemand."),
  ];
  return [
    ...(r.gesperrt ? [el("p", { textContent: `${r.gesperrt}.` })] : []),
    el("h3", { textContent: r.firma ? "Nutzer mit eigenem Passwort" : "Nutzer" }),
    quiet("Ein Klick auf einen Namen zeigt, was die Person sehen und ändern darf und durch welche Rolle."),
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
