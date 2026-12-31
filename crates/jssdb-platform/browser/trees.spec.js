"use strict";

// Hierarchies and lines of a structure, in reports and plannings, and the functions of a planning.

const { test, expect, filter, rows } = require("./platform");

/** The rows that are not folded away, each as its cells without the button. */
const expectShown = (page, expected) =>
  expect.poll(() => rows(page).evaluateAll((all) => all.filter((row) => !row.hidden).map((row) => [...row.cells].map((c) => c.textContent.replace(/[▸▾]/, "").trim())))).toEqual(expected);

const fold = (page, name) => page.locator("#inhalt").getByRole("button", { name, exact: true }).click();
const field = (page, ...of) => page.getByRole("textbox", { name: `Plan ${of.join(", ")}`, exact: true, includeHidden: true });
const number = async (locator) => Number((await locator.inputValue()).replaceAll(".", "").replace(",", "."));

async function enter(page, of, value) {
  await field(page, ...of).fill(value);
  await field(page, ...of).press("Enter");
  await expect(page.locator("#meldung")).not.toHaveText(/^(Speichert …)?$/);
}

test("the nodes of a hierarchy are folded, and stay so when the report is filtered", async ({ platform }) => {
  const page = await platform.signIn("anna", "#bericht/sortiment_bericht");
  const [other, leek] = [["(nicht zugeordnet)", "3.600,00"], ["L Lauch", "3.600,00"]];
  await expectShown(page, [["Frisches", "5.400,00"], ["Kernobst", "2.700,00"], ["A Apfel", "900,00"], ["B Birne", "1.800,00"], ["K Karotte", "2.700,00"], other, leek]);
  await fold(page, "Kernobst zuklappen");
  await expectShown(page, [["Frisches", "5.400,00"], ["Kernobst", "2.700,00"], ["K Karotte", "2.700,00"], other, leek]);
  await fold(page, "Frisches zuklappen");
  await expectShown(page, [["Frisches", "5.400,00"], other, leek]);
  // What was folded inside is still folded.
  await fold(page, "Frisches aufklappen");
  await expectShown(page, [["Frisches", "5.400,00"], ["Kernobst", "2.700,00"], ["K Karotte", "2.700,00"], other, leek]);
  await page.getByText("Aufteilen, filtern und sortieren").click();
  await filter(page, "Region", "Nord");
  await expectShown(page, [["Frisches", "1.800,00"], ["Kernobst", "900,00"], ["K Karotte", "900,00"], ["(nicht zugeordnet)", "1.200,00"], ["L Lauch", "1.200,00"]]);
});

test("somebody with limited rights sees only their part in the sums of the nodes", async ({ platform }) => {
  const page = await platform.signIn("nora", "#bericht/sortiment_bericht");
  await expectShown(page, [["Frisches", "1.800,00"], ["Kernobst", "900,00"], ["A Apfel", "300,00"], ["B Birne", "600,00"], ["K Karotte", "900,00"], ["(nicht zugeordnet)", "1.200,00"], ["L Lauch", "1.200,00"]]);
  // These plannings do not know the region, so nobody could say what Nora may see there.
  await expect(page.getByRole("link", { name: "Umsatzplan" })).toHaveCount(1);
  await expect(page.getByRole("link", { name: "Sortimentsplan" })).toHaveCount(0);
});

test("the lines of a structure keep their order, open and are computed", async ({ platform }) => {
  const page = await platform.signIn("anna", "#bericht/ergebnis_bericht");
  await expectShown(page, [["Obst", "2.700,00"], ["Gemüse", "6.300,00"], ["Obst je Gemüse", "42,9 %"]]);
  await fold(page, "Obst aufklappen");
  await expectShown(page, [["Obst", "2.700,00"], ["A Apfel", "900,00"], ["B Birne", "1.800,00"], ["Gemüse", "6.300,00"], ["Obst je Gemüse", "42,9 %"]]);
  await fold(page, "Obst zuklappen");
  await expect(rows(page).filter({ hasText: "A Apfel" })).toBeHidden();
});

test("a number for a node is spread over what is below it, and nowhere else", async ({ platform }) => {
  const page = await platform.signIn("anna", "#planung/sortimentsplan");
  await enter(page, ["Kernobst", "202701"], "900");
  for (const sum of ["Kernobst", "Frisches", "Summe"]) await expect(field(page, sum, "202701")).toHaveValue("900,00");
  const [apple, pear] = [await number(field(page, "A Apfel", "202701")), await number(field(page, "B Birne", "202701"))];
  expect(apple).toBeGreaterThan(0);
  expect(pear).toBeGreaterThan(0);
  expect(apple + pear).toBeCloseTo(900, 2);
  await enter(page, ["L Lauch", "202701"], "100");
  await expect(field(page, "(nicht zugeordnet)", "202701")).toHaveValue("100,00");
  await expect(field(page, "Frisches", "202701")).toHaveValue("900,00");
  await expect(field(page, "Summe", "Summe")).toHaveValue("1.000,00");
});

test("the computed lines of a structure follow the entries and cannot be entered", async ({ platform }) => {
  const page = await platform.signIn("anna", "#planung/ergebnisplan");
  await enter(page, ["Obst", "202701"], "100");
  await enter(page, ["Gemüse", "202701"], "400");
  const share = field(page, "Obst je Gemüse", "202701");
  await expect(share).toHaveValue("25,0");
  await expect(share).not.toBeEditable();
  await fold(page, "Obst aufklappen");
  await enter(page, ["A Apfel", "202701"], "150");
  const pear = await number(field(page, "B Birne", "202701"));
  expect(await number(field(page, "Obst", "202701"))).toBeCloseTo(150 + pear, 2);
  // The line that was opened stays open.
  await expect(field(page, "B Birne", "202701")).toBeVisible();
  await expect(field(page, "K Karotte", "202701")).toBeHidden();
});

test("a function computes a plan, is taken back as one, and refuses what is no number", async ({ platform }) => {
  const page = await platform.signIn("anna", "#planung/sortimentsplan");
  await page.getByText("Funktionen", { exact: true }).click();
  const percent = page.getByRole("textbox", { name: "Prozent" });
  await expect(percent).toHaveValue("5");
  await percent.fill("viel");
  await page.getByRole("button", { name: "Ausführen" }).click();
  await expect(page.locator("#meldung")).toHaveClass("fehler");
  await expect(percent).toHaveValue("viel");
  await percent.fill("10");
  await page.getByRole("button", { name: "Ausführen" }).click();
  await expect(page.locator("#meldung")).toContainText("12");
  await expect(field(page, "A Apfel", "202701")).toHaveValue("330,00");
  await expect(field(page, "Kernobst", "Summe")).toHaveValue("2.970,00");
  await expect(field(page, "Summe", "Summe")).toHaveValue("9.900,00");
  await expect(percent).toHaveValue("10");
  await page.getByRole("button", { name: "Rückgängig" }).click();
  await expect(field(page, "Summe", "Summe")).not.toHaveValue("9.900,00");
  await expect(field(page, "A Apfel", "202701")).not.toHaveValue("330,00");
});

test("whoever may only look at a planning gets no functions", async ({ platform }) => {
  const page = await platform.signIn("lea", "#planung/sortimentsplan");
  await expect(field(page, "Kernobst", "202701")).not.toBeEditable();
  await expect(page.getByText("Funktionen", { exact: true })).toHaveCount(0);
});
