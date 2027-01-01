"use strict";

const { test, expect } = require("./platform");

const field = (page, ...of) => page.getByRole("textbox", { name: `Plan ${of.join(", ")}`, exact: true });

test("a forecast is looked at, taken over and taken back", async ({ platform }) => {
  const page = await platform.signIn("anna", "#planung/stueckplan");
  await page.getByRole("button", { name: "Prognose" }).click();
  const dialog = page.getByRole("dialog", { name: "Prognose" });
  await expect(dialog).toContainText("Im Test an bekannten Werten lag die Prognose um");
  await expect(dialog.locator("svg")).toHaveCount(1);
  // What is known, what may come, and its two ends.
  await expect(dialog.locator(".legende li")).toHaveText(["Ist", "Prognose", "untere Grenze", "obere Grenze"]);
  const colours = await dialog.locator(".legende li i").evaluateAll((all) => all.map((i) => getComputedStyle(i).backgroundColor));
  expect(colours[2]).toBe(colours[3]);
  expect(new Set(colours).size).toBe(3);
  await dialog.getByRole("button", { name: "Süd" }).click();
  await expect(dialog.getByRole("button", { name: "Süd" })).toHaveAttribute("aria-pressed", "true");
  await expect(dialog.getByText("Auffällige Ist-Werte (1)")).toBeVisible();
  await expect(dialog.getByRole("row", { name: /Süd 202605/ })).toBeVisible();
  await dialog.getByRole("button", { name: "In die Planung übernehmen" }).click();
  await expect(page.locator("#meldung")).toContainText("Prognose übernommen, geänderte Werte: 24.");
  await expect(field(page, "Nord", "202712")).toHaveValue(/^2\.[5-9]\d\d$/);
  await page.getByRole("button", { name: "Rückgängig" }).click();
  await expect(field(page, "Nord", "202712")).toHaveValue("");
});

test("with an earlier last month the forecast is another one", async ({ platform }) => {
  const page = await platform.signIn("anna", "#planung/stueckplan");
  await page.getByRole("button", { name: "Prognose" }).click();
  const dialog = page.getByRole("dialog", { name: "Prognose" });
  const sum = dialog.getByRole("row", { name: /^Nord/ }).getByRole("cell").last();
  const before = await sum.textContent();
  await dialog.getByLabel("Ist-Werte zählen bis").selectOption("202609");
  await expect(sum).not.toHaveText(before);
  await dialog.getByRole("button", { name: "Abbrechen" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(field(page, "Nord", "202712")).toHaveValue("");
});

test("whoever may only look at a planning looks at its forecast too", async ({ platform }) => {
  const page = await platform.signIn("nora", "#planung/stueckplan");
  await page.getByRole("button", { name: "Prognose" }).click();
  const dialog = page.getByRole("dialog", { name: "Prognose" });
  await expect(dialog.getByRole("button", { name: "Nord" })).toBeVisible();
  await expect(dialog.getByText("Süd")).toHaveCount(0);
  await expect(dialog.getByRole("button", { name: "In die Planung übernehmen" })).toHaveCount(0);
});
