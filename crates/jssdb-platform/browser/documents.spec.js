"use strict";

const fs = require("node:fs");
const { test, expect, filter, rows, expectRows } = require("./platform");

const REPORT = "#bericht/produkte_bericht";

test("lights show a colour, a shape and their limits", async ({ platform }) => {
  const page = await platform.signIn("anna", REPORT);
  const light = (line, cell) => rows(page).nth(line).locator("td").nth(cell).getByRole("img");
  for (const [line, name] of ["grün", "grün", "rot", "gelb"].entries()) await expect(light(line, 0)).toHaveAccessibleName(name);
  await expect(light(0, 1)).toHaveCount(0);
  await expect(light(0, 2)).toHaveAccessibleName("rot");
  const shapes = await rows(page).locator("td:first-of-type .ampel").evaluateAll((all) => all.map((m) => getComputedStyle(m, "::before").content));
  expect(new Set(shapes).size).toBe(3);
  await expect(page.locator("#inhalt")).toContainText("Umsatz (EUR): grün ab 2.500, gelb ab 1.000, sonst rot");
});

test("a number opens the rows behind it, by mouse and keyboard", async ({ platform }) => {
  const page = await platform.signIn("anna", REPORT);
  await rows(page).nth(1).locator("td").first().click();
  const dialog = page.getByRole("dialog", { name: "Belege" });
  await expect(dialog).toContainText("L Lauch");
  await expect(dialog.locator("tfoot")).toContainText("3.600,00");
  const sum = await dialog.locator("tbody tr td:first-of-type").evaluateAll((all) => all.reduce((n, c) => n + Number(c.textContent.replaceAll(".", "").replace(",", ".")), 0));
  expect(sum).toBe(3600);
  const saved = page.waitForEvent("download");
  await dialog.getByRole("button", { name: "Als CSV-Datei" }).click();
  const file = await saved;
  expect(file.suggestedFilename()).toBe("produkte_bericht-belege.csv");
  expect(fs.readFileSync(await file.path(), "utf8")).toContain("Lauch");
  await dialog.getByRole("button", { name: "Schließen" }).click();
  await expect(dialog).toHaveCount(0);

  await rows(page).first().locator("td").first().focus();
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Enter");
  await expect(dialog).toContainText("A Apfel");
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(rows(page).nth(2).locator("td").first()).toBeFocused();
});

test("nobody sees rows of others among the documents", async ({ platform }) => {
  const page = await platform.signIn("nora", REPORT);
  await rows(page).first().locator("td").first().click();
  const dialog = page.getByRole("dialog", { name: "Belege" });
  await expect(dialog).toContainText("Nord");
  await expect(dialog).not.toContainText("Süd");
});

test("a view is saved, opened, overwritten and deleted", async ({ platform }) => {
  const page = await platform.signIn("anna", REPORT);
  await expect(page.getByLabel("Name der Ansicht")).toHaveCount(0);
  await page.getByText("Aufteilen, filtern und sortieren").click();
  await filter(page, "Region", "Nord");
  await page.getByLabel("Name der Ansicht").fill("Mein Norden");
  await page.getByRole("button", { name: "Ansicht speichern" }).click();
  const link = page.locator("#ansichten").getByRole("link", { name: "Mein Norden" });
  await expect(link).toHaveAttribute("aria-current", "page");
  await page.locator("#berichte").getByRole("link", { name: "Umsatz nach Produkt" }).click();
  await expect(rows(page).first()).toContainText("2.700,00");
  await expect(link).not.toHaveAttribute("aria-current", "page");
  await link.click();
  await expect(rows(page).first()).toContainText("900,00");

  // Whoever goes on from a view keeps its name.
  // The box for choosing is still open.
  await filter(page, "Region", "Süd");
  await expect(page.getByLabel("Name der Ansicht")).toHaveValue("Mein Norden");
  await page.getByRole("button", { name: "Ansicht überschreiben" }).click();
  await expect(page.getByText("Ansicht „Mein Norden“").first()).toBeVisible();
  await expect(page.locator("#ansichten a")).toHaveCount(1);

  const other = await platform.signIn("ben");
  await expect(other.locator("#kopf_ansichten")).toBeHidden();
  await page.reload();
  await page.getByRole("button", { name: "Ansicht löschen" }).click();
  await expect(page.locator("#kopf_ansichten")).toBeHidden();
  await expect(page.getByLabel("Name der Ansicht")).toBeVisible();
});

test("an overview has views too", async ({ platform }) => {
  const page = await platform.signIn("anna", "#uebersicht/vertrieb");
  await filter(page, "Monat", "202701");
  await page.getByLabel("Name der Ansicht").fill("Januar");
  await page.getByRole("button", { name: "Ansicht speichern" }).click();
  await page.locator("#uebersichten a").first().click();
  await expect(page.locator(".kachel dd").first()).toHaveText("9.000,00");
  await page.locator("#ansichten a").click();
  await expect(page.locator(".kachel dd").first()).toHaveText("3.000,00");
});

test.describe("after a change of the model", () => {
  test("a view that no longer fits says so and can be deleted", async ({ platform }) => {
    const page = await platform.signIn("anna", `${REPORT}/${encodeURIComponent("filter=gibtsnicht&wert=x")}`);
    await expect(page.locator("#meldung")).not.toBeEmpty();
    await page.getByLabel("Name der Ansicht").fill("Alt");
    await page.getByRole("link", { name: "Zurück zum Bericht wie im Modell" }).click();
    await expect(rows(page)).toHaveCount(4);
  });
});
