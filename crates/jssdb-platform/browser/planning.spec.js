"use strict";

const fs = require("node:fs");
const { test, expect } = require("./platform");

const PLAN = "#planung/umsatzplan";
const field = (page, ...of) => page.getByRole("textbox", { name: `Plan ${of.join(", ")}`, exact: true });
const ANY = ["Summe", "Summe", "Summe"];

/** Enter a value as people do, and wait until it is saved. */
async function enter(page, of, value) {
  await field(page, ...of).fill(value);
  await field(page, ...of).press("Enter");
  await expect(page.locator("#meldung")).not.toHaveText(/^(Speichert …)?$/);
}

test("an entry is saved, adds up and can be taken back", async ({ platform }) => {
  const page = await platform.signIn("anna", PLAN);
  await enter(page, ["Nord", "A Apfel", "202701"], "500");
  await expect(field(page, ...ANY)).toHaveValue("500,00");
  await enter(page, ["Süd", "B Birne", "202702"], "1.250,5");
  await expect(field(page, "Süd", "B Birne", "202702")).toHaveValue("1.250,50");
  await expect(field(page, ...ANY)).toHaveValue("1.750,50");
  // It is on the server, not only on the page.
  await page.reload();
  await expect(field(page, ...ANY)).toHaveValue("1.750,50");
  await page.getByRole("button", { name: "Rückgängig" }).click();
  await expect(field(page, ...ANY)).toHaveValue("500,00");
  await page.getByRole("button", { name: "Rückgängig" }).click();
  await expect(field(page, "Nord", "A Apfel", "202701")).not.toHaveValue("500,00");
});

test("a new sum is spread over the values below it", async ({ platform }) => {
  const page = await platform.signIn("anna", PLAN);
  await enter(page, ["Nord", "A Apfel", "Summe"], "600");
  for (const month of ["202701", "202702", "202703"]) await expect(field(page, "Nord", "A Apfel", month)).toHaveValue("200,00");
  await page.getByRole("button", { name: "Rückgängig" }).click();
  await expect(field(page, "Nord", "A Apfel", "202702")).not.toHaveValue("200,00");
});

test("the keyboard leads through the entries of a column", async ({ platform }) => {
  const page = await platform.signIn("anna", PLAN);
  await field(page, "Nord", "A Apfel", "202701").focus();
  await page.keyboard.type("10");
  await page.keyboard.press("Enter");
  await page.keyboard.type("20");
  await page.keyboard.press("Enter");
  await page.keyboard.type("30");
  await page.keyboard.press("Enter");
  await expect(field(page, "Summe", "Summe", "202701")).toHaveValue("60,00");
  await expect(field(page, "Nord", "B Birne", "202701")).toHaveValue("20,00");
  await expect(field(page, "Nord", "L Lauch", "202701")).toBeFocused();
});

test("what is no number is refused and stays to be corrected", async ({ platform }) => {
  const page = await platform.signIn("anna", PLAN);
  const at = field(page, "Nord", "A Apfel", "202701");
  await at.fill("viel");
  await at.press("Tab");
  await expect(page.locator("#meldung")).toHaveClass("fehler");
  await expect(at).toHaveAttribute("aria-invalid", "true");
  await expect(at).toHaveValue("viel");
  // The message says what to do about it.
  for (const [typed, hint] of [["1.5", "Dezimalzeichen ist das Komma"], ["1,555", "höchstens 2 Nachkommastellen"]]) {
    await at.fill(typed);
    await at.press("Tab");
    await expect(page.locator("#meldung")).toContainText(hint);
  }
  await enter(page, ["Nord", "A Apfel", "202701"], "70");
  await expect(field(page, ...ANY)).toHaveValue("70,00");
  await expect(page.locator("#meldung")).not.toHaveClass("fehler");
});

test("of two people who change the same value the second one is told", async ({ platform }) => {
  const anna = await platform.signIn("anna", PLAN);
  const ben = await platform.signIn("ben", PLAN);
  const at = ["Nord", "A Apfel", "202701"];
  await expect(field(ben, ...at)).toBeVisible();
  // Ben has not seen Anna's entry when he leaves the field.
  await ben.route("**/api/zustand*", (route) => route.abort());
  await enter(anna, at, "100");
  await field(ben, ...at).fill("999");
  await field(ben, ...at).press("Tab");
  await expect(ben.locator("#meldung")).toHaveClass("fehler");
  await expect(field(ben, ...at)).toHaveValue("100,00");
  // Now that he knows, his entry counts.
  await enter(ben, at, "999");
  await expect(field(ben, ...ANY)).toHaveValue("999,00");
  await expect(field(anna, ...at)).toHaveValue("999,00");
});

test("entries of others appear and leave alone what somebody is typing", async ({ platform }) => {
  const anna = await platform.signIn("anna", PLAN);
  const ben = await platform.signIn("ben", PLAN);
  const his = field(ben, "Süd", "L Lauch", "202703");
  await his.fill("12");
  await enter(anna, ["Nord", "A Apfel", "202701"], "100");
  await expect(field(ben, "Nord", "A Apfel", "202701")).toHaveValue("100,00");
  await expect(his).toHaveValue("12");
  await expect(his).toBeFocused();
  await his.press("Tab");
  await expect(field(anna, ...ANY)).toHaveValue("112,00");
});

test("a draft is seen by its author only until it is published", async ({ platform }) => {
  const anna = await platform.signIn("anna", PLAN);
  const ben = await platform.signIn("ben", PLAN);
  await anna.getByLabel("Entwurf").check();
  await expect(anna.locator("#hinweis")).toContainText("Das ist dein Entwurf");
  await enter(anna, ["Nord", "A Apfel", "202701"], "100");
  await ben.reload();
  await expect(field(ben, "Nord", "A Apfel", "202701")).toHaveValue("");
  await anna.getByRole("button", { name: "Veröffentlichen" }).click();
  await expect(field(ben, "Nord", "A Apfel", "202701")).toHaveValue("100,00");
});

test("a plan is submitted, returned, submitted again and approved", async ({ platform }) => {
  const anna = await platform.signIn("anna", PLAN);
  const lea = await platform.signIn("lea", PLAN);
  const at = ["Nord", "A Apfel", "202701"];
  await expect(field(lea, ...at)).not.toBeEditable();
  await enter(anna, at, "100");
  await anna.getByRole("button", { name: "Zur Freigabe einreichen" }).click();
  await expect(anna.locator(".freigabe")).toContainText("eingereicht von anna");
  // Nothing is offered that would be refused now.
  await expect(anna.getByRole("button", { name: "Zeile hinzufügen" })).toHaveCount(0);
  await expect(anna.getByRole("button", { name: "Rückgängig" })).toHaveCount(0);
  await expect(field(anna, ...at)).not.toBeEditable();

  await lea.getByLabel("Bemerkung zur Freigabe").fill("Bitte höher");
  await lea.getByRole("button", { name: "Zurückgeben" }).click();
  await expect(anna.locator(".freigabe")).toContainText("Bitte höher");
  await enter(anna, at, "150");
  await anna.getByRole("button", { name: "Zur Freigabe einreichen" }).click();
  await lea.getByRole("button", { name: "Freigeben" }).click();
  await expect(anna.locator(".freigabe")).toContainText("freigegeben von lea");
  await expect(field(anna, ...at)).not.toBeEditable();
  await expect(field(anna, ...at)).toHaveValue("150,00");
});

test("a comment stays with its value", async ({ platform }) => {
  const anna = await platform.signIn("anna", PLAN);
  const at = ["Nord", "A Apfel", "202701"];
  await field(anna, ...at).focus();
  await anna.getByLabel("Neuer Kommentar").fill("<b>Messe</b> im Januar");
  await anna.getByRole("button", { name: "Kommentieren" }).click();
  await expect(anna.locator("#kommentare p")).toContainText("<b>Messe</b> im Januar");
  const lea = await platform.signIn("lea", PLAN);
  await expect(lea.locator("td.kommentiert")).toHaveCount(1);
  await field(lea, ...at).focus();
  await expect(lea.locator("#kommentare p")).toContainText("anna");
});

test("the form goes to Excel and back", async ({ platform }) => {
  const page = await platform.signIn("anna", PLAN);
  await enter(page, ["Nord", "A Apfel", "202701"], "100");
  const saved = page.waitForEvent("download");
  await page.getByRole("button", { name: "Als Excel-Datei" }).click();
  const file = await saved;
  expect(file.suggestedFilename()).toBe("umsatzplan_plan.xlsx");
  await enter(page, ["Süd", "A Apfel", "202701"], "50");
  // The file says nothing new, so it takes nothing back either.
  await page.locator("input[type=file]").setInputFiles({ name: "plan.xlsx", mimeType: "application/octet-stream", buffer: fs.readFileSync(await file.path()) });
  await expect(page.locator("#meldung")).toContainText("Die Datei ändert nichts");
  await expect(field(page, ...ANY)).toHaveValue("150,00");
  await page.locator("input[type=file]").setInputFiles({ name: "plan.xlsx", mimeType: "application/octet-stream", buffer: Buffer.from("no workbook") });
  await expect(page.locator("#meldung")).toHaveClass("fehler");
});

test("rows and columns are added by name", async ({ platform }) => {
  const page = await platform.signIn("anna", PLAN);
  await page.getByPlaceholder("Monat").fill("202704");
  await page.getByRole("button", { name: "Spalte hinzufügen" }).click();
  await enter(page, ["Nord", "A Apfel", "202704"], "80");
  await page.getByPlaceholder("Region").fill("West");
  await page.getByPlaceholder("Produkt").fill("B");
  await page.getByRole("button", { name: "Zeile hinzufügen" }).click();
  await enter(page, ["West", "B", "202704"], "20");
  await page.reload();
  await expect(field(page, "Summe", "Summe", "202704")).toHaveValue("100,00");
  await expect(field(page, "West", "B Birne", "202704")).toHaveValue("20,00");
});

test("a closed month cannot be changed until it is opened again", async ({ platform }) => {
  const adam = await platform.signIn("adam", PLAN);
  const anna = await platform.signIn("anna", PLAN);
  await adam.getByRole("button", { name: "202701 sperren" }).click();
  await expect(field(anna, "Nord", "A Apfel", "202701")).not.toBeEditable();
  await expect(field(anna, "Nord", "A Apfel", "202702")).toBeEditable();
  await adam.getByRole("button", { name: "202701 entsperren" }).click();
  await expect(field(anna, "Nord", "A Apfel", "202701")).toBeEditable();
});

test.describe("after the merkmale of a planning were changed", () => {
  test.use({ changed: [[["planungen/ergebnisplan.yaml", "[produkt, monat]", "[region, produkt, monat]"]], { option: true }] });

  test("the page says that a run is needed, and shows the planning after it", async ({ platform }) => {
    const anna = await platform.signIn("anna", "#planung/ergebnisplan");
    await expect(anna.locator("#meldung")).toContainText("Die Merkmale dieser Planung wurden geändert");
    await expect(anna.locator("#meldung")).not.toContainText("unknown");
    const adam = await platform.signIn("adam", "#planung/ergebnisplan");
    await expect(adam.locator("#meldung")).toContainText("Lade die Daten neu, mit 'Modell und Daten laden'");
    await adam.getByRole("button", { name: "Modell und Daten laden" }).click();
    await expect(adam.locator("#meldung")).toContainText("Modell und Daten sind geladen.");
    await expect(adam.locator("#inhalt thead")).toContainText("Region");
    await anna.reload();
    await expect(anna.locator("#inhalt thead")).toContainText("Region");
  });
});
