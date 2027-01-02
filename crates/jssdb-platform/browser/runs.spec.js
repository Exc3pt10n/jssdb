"use strict";

const fs = require("node:fs");
const path = require("node:path");
const { test, expect, expectRows } = require("./platform");

const deliver = (platform, name, ...lines) => fs.writeFileSync(path.join(platform.project, "daten", name), ["region,produkt,monat,umsatz,marge", ...lines, ""].join("\n"));

test("new data are loaded from the page, and open reports follow", async ({ platform }) => {
  const anna = await platform.signIn("anna", "#bericht/regionen");
  await expectRows(anna, [["Nord", "3.000,00"], ["Süd", "6.000,00"]]);
  const adam = await platform.signIn("adam", "#laeufe/alle");
  await expect(adam.locator("details.lauf summary").last()).toContainText("124 gelesen");
  deliver(platform, "umsatz_2028.csv", "West,A,202801,50.00,5.00", "West,A,Januar,1.00,1.00");
  await adam.getByRole("button", { name: "Jetzt laden" }).click();
  await expect(adam.locator("#meldung")).toContainText("Modell und Daten sind geladen.");
  await expectRows(anna, [["Nord", "3.000,00"], ["Süd", "6.000,00"], ["West", "50,00"]]);

  // The line that could not be read is there to look at.
  const table = adam.getByRole("row", { name: /^umsatz_roh/ }).first();
  await expect(table.getByRole("cell").nth(4)).toHaveText("1");
  await table.getByRole("link", { name: "umsatz_roh" }).click();
  await expect(adam.getByRole("heading", { name: "Aussortierte Zeilen: 1" })).toBeVisible();
  await expect(adam.getByRole("cell", { name: "Januar", exact: true })).toBeVisible();
});

test("a failed run says why, changes nothing and can be repeated", async ({ platform }) => {
  const adam = await platform.signIn("adam", "#laeufe/alle");
  const products = path.join(platform.project, "daten", "produkte.csv");
  const good = fs.readFileSync(products, "utf8");
  fs.writeFileSync(products, "produkt,name\nA,Apfel\n");
  await adam.getByRole("button", { name: "Jetzt laden" }).click();
  await expect(adam.locator("#meldung")).toHaveClass("fehler");
  const latest = adam.locator("#inhalt details.lauf[open]");
  await expect(latest).toContainText("Nichts aus diesem Lauf ist gespeichert");
  await expect(latest).toContainText("produktname");
  fs.writeFileSync(products, `${good}Z,Zwiebel,Gemüse\n`);
  await adam.getByRole("button", { name: "Lauf wiederholen" }).click();
  await expect(adam.locator("#meldung")).toContainText("Modell und Daten sind geladen.");
  await expect(adam.getByRole("button", { name: "Jetzt laden" })).toBeVisible();
});

test("the log names who changed a plan", async ({ platform }) => {
  const anna = await platform.signIn("anna", "#planung/umsatzplan");
  await anna.getByLabel("Plan Nord, A Apfel, 202701").fill("500");
  await anna.keyboard.press("Enter");
  await expect(anna.getByLabel("Plan Summe, Summe, Summe")).toHaveValue("500,00");
  const adam = await platform.signIn("adam", "#protokoll/planung");
  await expect(adam.getByRole("row").nth(1)).toContainText("anna");
  await expect(adam.getByRole("row").nth(1)).toContainText("umsatzplan, Version plan: geänderte Werte: 1");
});

test.describe("with areas that start by themselves", () => {
  // With two entries alone, Playwright would take the second one for options.
  test.use({ changed: [[
    ["zeitplan.yaml", "", "gemeinsam:\n  bei_datei: daten/fertig.txt\n  wiederholen: {hoechstens: 3, nach_minuten: 5}\n"],
    ["bereiche/nachlauf.yaml", "", "bereich: nachlauf\nbezeichnung: Nachlauf\nnach: [gemeinsam]\n"],
  ], { option: true }] });

  test("a new file starts a run, and its end the next one", async ({ platform }) => {
    test.setTimeout(90_000);
    const adam = await platform.signIn("adam", "#laeufe/alle");
    const shared = adam.getByRole("row", { name: /^Gemeinsames/ });
    const next = adam.getByRole("row", { name: /^Nachlauf/ });
    await expect(shared).toContainText("bei neuer Datei daten/fertig.txt; nach einem Fehler noch 3 Mal, jeweils nach 5 Minuten");
    await expect(shared).toContainText("wartet auf eine neue Datei");
    await expect(next).toContainText("wartet auf gemeinsam");
    await adam.getByRole("button", { name: "Nachlauf jetzt laden" }).click();
    await expect(adam.locator("#meldung")).toContainText("Nachlauf ist geladen.");
    await expect(adam.locator("details.lauf summary", { hasText: "Seite, nur Bereich nachlauf" })).toBeVisible();

    deliver(platform, "umsatz_2028.csv", "West,A,202801,50.00,5.00");
    fs.writeFileSync(path.join(platform.project, "daten", "fertig.txt"), "");
    await expect(adam.locator("details.lauf summary", { hasText: "Nach gemeinsam, nur Bereich nachlauf" })).toBeVisible({ timeout: 45_000 });
    await expect(adam.locator("details.lauf summary", { hasText: "Neue Datei, nur Bereich gemeinsam" })).toContainText("1 neu");
  });
});
