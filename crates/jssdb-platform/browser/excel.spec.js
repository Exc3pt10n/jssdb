"use strict";

const fs = require("node:fs");
const { test, expect } = require("./platform");
const { fill } = require("./excel");

const PLAN = "#planung/umsatzplan";
const field = (page, ...of) => page.getByRole("textbox", { name: `Plan ${of.join(", ")}`, exact: true });
const lines = (table) => table.locator("tbody tr").evaluateAll((all) => all.map((row) => [...row.cells].map((c) => c.textContent)));

/** The form as Excel file. */
async function save(page) {
  const saved = page.waitForEvent("download");
  await page.getByRole("button", { name: "Als Excel-Datei" }).click();
  return fs.readFileSync(await (await saved).path());
}

/** Choose a file. Resolves to the window with its changes. */
async function load(page, buffer) {
  const chooser = page.waitForEvent("filechooser");
  await page.getByRole("button", { name: "Excel-Datei einlesen" }).click();
  await (await chooser).setFiles({ name: "plan.xlsx", mimeType: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", buffer });
  return page.getByRole("dialog", { name: "Das ändert die Datei" });
}

test("a filled Excel file shows what it changes before it is loaded", async ({ platform }) => {
  const page = await platform.signIn("anna", PLAN);
  const file = await save(page);
  // Region, product, its name, and then the months.
  const filled = fill(file, { D2: 500, E3: 1250.5 });
  const dialog = await load(page, filled);
  await expect(dialog.getByRole("table")).toHaveCount(1);
  await expect(dialog.getByRole("columnheader", { name: "Umsatz (EUR) jetzt" })).toBeVisible();
  expect(await lines(dialog.getByRole("table"))).toEqual([["Nord", "A Apfel", "202701", "", "500,00"], ["Nord", "B Birne", "202702", "", "1.250,50"]]);
  await dialog.getByRole("button", { name: "Abbrechen" }).click();
  await expect(page.locator("#meldung")).toContainText("Nicht eingelesen");
  await expect(field(page, "Summe", "Summe", "Summe")).toHaveValue("");

  await (await load(page, filled)).getByRole("button", { name: "2 Werte übernehmen" }).click();
  await expect(field(page, "Summe", "Summe", "Summe")).toHaveValue("1.750,50");
  // Loaded again, the same file changes nothing.
  await load(page, filled);
  await expect(page.locator("#meldung")).toContainText("Die Datei ändert nichts");
  await page.getByRole("button", { name: "Rückgängig" }).click();
  await expect(field(page, "Summe", "Summe", "Summe")).not.toHaveValue("1.750,50");
});

test("what somebody else has changed since stays, unless it is chosen", async ({ platform }) => {
  const anna = await platform.signIn("anna", PLAN);
  const filled = fill(await save(anna), { D2: 500, E2: 600 });
  const ben = await platform.signIn("ben", PLAN);
  const bens = async (month, value) => {
    await field(ben, "Nord", "A Apfel", month).fill(value);
    await field(ben, "Nord", "A Apfel", month).press("Enter");
    await expect(ben.locator("#meldung")).toHaveText("Gespeichert.");
  };
  await bens("202701", "70");
  let dialog = await load(anna, filled);
  await expect(dialog.getByText("Inzwischen von anderen geändert")).toBeVisible();
  const conflicts = () => dialog.getByRole("table").last();
  expect(await lines(conflicts())).toEqual([["Nord", "A Apfel", "202701", "0,00", "70,00", "500,00", ""]]);
  await expect(dialog.getByRole("button", { name: "1 Wert übernehmen" })).toBeVisible();

  // While Anna looks at it, Ben goes on. She is shown the changes anew.
  await bens("202701", "80");
  await dialog.getByRole("button", { name: "1 Wert übernehmen" }).click();
  await expect(dialog.locator(".fehler")).toContainText("noch einmal");
  expect(await lines(conflicts())).toEqual([["Nord", "A Apfel", "202701", "0,00", "80,00", "500,00", ""]]);
  await dialog.getByRole("button", { name: "1 Wert übernehmen" }).click();
  await expect(field(anna, "Nord", "A Apfel", "202702")).toHaveValue("600,00");
  await expect(field(anna, "Nord", "A Apfel", "202701")).toHaveValue("80,00");

  dialog = await load(anna, filled);
  await expect(dialog.getByRole("button", { name: "0 Werte übernehmen" })).toBeDisabled();
  await dialog.getByRole("checkbox", { name: "Meinen Wert nehmen für Nord, A Apfel, 202701" }).check();
  await dialog.getByRole("button", { name: "1 Wert übernehmen" }).click();
  await expect(field(anna, "Nord", "A Apfel", "202701")).toHaveValue("500,00");
});

test("a file of another planning is refused", async ({ platform }) => {
  const page = await platform.signIn("anna", "#planung/sortimentsplan");
  await expect(field(page, "Summe", "Summe")).toBeVisible();
  const other = await save(page);
  await page.goto(`/${PLAN}`);
  await expect(field(page, "Summe", "Summe", "Summe")).toBeVisible();
  await load(page, other);
  await expect(page.locator("#meldung")).toContainText("Sortimentsplan".toLowerCase());
  await expect(page.locator("#meldung")).toHaveClass("fehler");
});
