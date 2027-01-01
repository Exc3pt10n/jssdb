"use strict";

const fs = require("node:fs");
const path = require("node:path");
const { test, expect, expectRows } = require("./platform");

const csv = (name, ...lines) => ({ name, mimeType: "text/csv", buffer: Buffer.from(["region,produkt,monat,umsatz,marge", ...lines, ""].join("\n")) });
const choose = (page, file) => page.locator("input[type=file]").setInputFiles(file);

test("somebody brings a file, sees what it changes, and only then it is loaded", async ({ platform }) => {
  const anna = await platform.signIn("anna", "#bericht/regionen");
  await expectRows(anna, [["Nord", "3.000,00"], ["Süd", "6.000,00"]]);
  await expect(anna.getByRole("link", { name: "Dateien hochladen" })).toBeHidden();
  const bo = await platform.signIn("bo");
  await bo.getByRole("link", { name: "Dateien hochladen" }).click();
  // Only the table that the role names, and no messages of runs.
  await expect(bo.locator("#inhalt tbody tr")).toHaveCount(1);
  await expect(bo.getByRole("link", { name: "Ladeläufe" })).toBeHidden();

  const there = (name) => fs.existsSync(path.join(platform.project, "daten", name));
  await choose(bo, csv("umsatz_2028.csv", "West,A,202801,50.00,5.00", "West,A,Januar,1.00,1.00"));
  const dialog = bo.getByRole("dialog");
  await expect(dialog).toContainText("daten/umsatz_2028.csv");
  await expect(dialog.getByRole("row", { name: /^umsatz_roh/ })).toContainText("25");
  await expect(dialog).toContainText("Januar");
  await dialog.getByRole("button", { name: "Abbrechen" }).click();
  await expect(bo.locator("#meldung")).toContainText("alles ist wie vorher");
  await expect.poll(() => fs.existsSync(path.join(platform.project, ".hochgeladen"))).toBe(false);
  expect(there("umsatz_2028.csv")).toBe(false);

  await choose(bo, csv("umsatz_2028.csv", "West,A,202801,50.00,5.00"));
  await dialog.getByRole("button", { name: "Übernehmen und laden" }).click();
  await expect(bo.locator("#meldung")).toContainText("daten/umsatz_2028.csv ist geladen.");
  await expect(bo.locator("#inhalt tbody tr")).toContainText("25");
  expect(there("umsatz_2028.csv")).toBe(true);
  await expectRows(anna, [["Nord", "3.000,00"], ["Süd", "6.000,00"], ["West", "50,00"]]);

  // What does not fit says why, and the page goes on.
  await choose(bo, csv("umsatz_2028.csv", "West,A,202802,50.00,5.00"));
  await expect(bo.locator("#meldung")).toContainText("gibt es dort schon");
  await choose(bo, csv("anderes.csv", "West,A,202802,50.00,5.00"));
  await expect(bo.locator("#meldung")).toContainText("passt nicht zu 'umsatz_roh'");
  await expect(bo.getByRole("button", { name: "Datei für umsatz_roh wählen" })).toBeEnabled();
});
