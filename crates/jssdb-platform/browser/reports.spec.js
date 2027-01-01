"use strict";

const fs = require("node:fs");
const { test, expect, expectRows, filter, rows } = require("./platform");

const ALL = [
  ["Gemüse", "K Karotte", "2.700,00", "270,00", "10,0"],
  ["Gemüse", "L Lauch", "3.600,00", "360,00", "10,0"],
  ["Obst", "A Apfel", "900,00", "90,00", "10,0"],
  ["Obst", "B Birne", "1.800,00", "180,00", "10,0"],
];

test("a report is filtered, taken back and laid out anew", async ({ platform }) => {
  const page = await platform.signIn("anna", "#bericht/produkte_bericht");
  await expectRows(page, ALL);
  await page.getByText("Aufteilen, filtern und sortieren").click();
  await filter(page, "Region", "Nord");
  await expectRows(page, [
    ["Gemüse", "K Karotte", "900,00", "90,00", "10,0"],
    ["Gemüse", "L Lauch", "1.200,00", "120,00", "10,0"],
    ["Obst", "A Apfel", "300,00", "30,00", "10,0"],
    ["Obst", "B Birne", "600,00", "60,00", "10,0"],
  ]);
  await expect(page.locator("#hinweis")).toContainText("Nord");
  // The address says it all, for a bookmark or a colleague.
  await page.reload();
  await expect(rows(page).first()).toContainText("900,00");
  await page.goBack();
  await expectRows(page, ALL);

  await page.getByText("Aufteilen, filtern und sortieren").click();
  await page.getByLabel("Region zeigen").selectOption("in Spalten");
  await expect(page.locator("#inhalt thead")).toContainText("Süd");
  await expect(rows(page).first().locator("td")).toHaveText(["900,00", "90,00", "10,0", "1.800,00", "180,00", "10,0"]);
  await page.getByRole("button", { name: "Zurück zum Bericht wie im Modell" }).click();
  await expectRows(page, ALL);
});

test("a filter can leave out instead", async ({ platform }) => {
  const page = await platform.signIn("anna", "#bericht/produkte_bericht");
  await page.getByText("Aufteilen, filtern und sortieren").click();
  const line = page.locator("#aktionen .merkmal").filter({ has: page.locator("strong", { hasText: "Produkt" }) }).first();
  await line.locator("summary").click();
  await line.getByLabel("Was angekreuzt ist").selectOption("alle außer angekreuzten");
  await line.getByRole("checkbox", { name: "Apfel" }).check();
  await line.getByRole("button", { name: "Anwenden" }).click();
  await expectRows(page, [ALL[0], ALL[1], ALL[3]]);
  await expect(page.locator("#hinweis")).toContainText("alle außer A");
  // Opened again, it says what was chosen.
  await line.locator("summary").click();
  await expect(line.getByLabel("Was angekreuzt ist")).toHaveValue("ausser");
  await expect(line.getByRole("checkbox", { name: "Apfel" })).toBeChecked();
});

test("a report is sorted and saved as it is shown", async ({ platform }) => {
  const page = await platform.signIn("anna", "#bericht/regionen");
  await page.getByText("Aufteilen, filtern und sortieren").click();
  await page.getByLabel("Sortieren nach").selectOption({ index: 1 });
  await expectRows(page, [["Süd", "6.000,00"], ["Nord", "3.000,00"]]);
  const saved = page.waitForEvent("download");
  await page.getByRole("button", { name: "Als CSV-Datei" }).click();
  const file = await saved;
  expect(file.suggestedFilename()).toBe("regionen.csv");
  const text = fs.readFileSync(await file.path(), "utf8");
  expect(text.indexOf("Süd")).toBeLessThan(text.indexOf("Nord"));
  expect(text).toContain("6000,00");
});

test("a click on a bar leads from an overview into the report", async ({ platform }) => {
  const page = await platform.signIn("anna");
  // The first overview is the page that everybody starts with.
  await expect(page.getByRole("heading", { name: "Vertrieb" })).toBeVisible();
  const total = page.locator(".kachel").filter({ hasText: "Gesamt" });
  await expect(total.locator("dd")).toHaveText(["9.000,00", "900,00", "10,0"]);
  await page.locator(".kachel path[data-reihe]").first().click();
  await expect(page.locator("#titel")).toHaveText("Umsatz nach Region");
  await expectRows(page, [["Nord", "3.000,00"]]);
  await page.goBack();
  await expect(total.locator("dd").first()).toHaveText("9.000,00");
});

test("the filter of an overview holds for all tiles and goes along to a report", async ({ platform }) => {
  const page = await platform.signIn("anna", "#uebersicht/vertrieb");
  await filter(page, "Monat", "202701");
  await expect(page.locator(".kachel dd").first()).toHaveText("3.000,00");
  await expect(page.locator(".kachel table tbody tr").first()).toContainText("900,00");
  await page.locator(".kachel").getByRole("link", { name: "Umsatz nach Region" }).click();
  await expect(page.locator("#titel")).toHaveText("Umsatz nach Region");
  await expectRows(page, [["Nord", "1.000,00"], ["Süd", "2.000,00"]]);
});

const MANY = `kacheln:
  - {bericht: produkte_bericht, als: zahl, breite: ganz, titel: Gesamt}
  - {bericht: produkte_bericht, als: tabelle}
${"  - regionen\n".repeat(6)}`;

test.describe("with many tiles", () => {
  // Two entries alone would be read as a value and its options, so the options are named.
  test.use({ changed: [[["uebersichten/vertrieb.yaml", /kacheln:[^]*/, MANY], ["aussehen.yaml", "", "farben: violett"]], { option: true }] });

  test("tiles fill the width without gaps, and keep their order on a phone", async ({ platform }) => {
    const page = await platform.signIn("anna", "", { viewport: { width: 2200, height: 1200 } });
    await expect(page.locator(".kachel path[data-reihe]")).toHaveCount(12);
    const places = () => page.locator(".kachel").evaluateAll((all) => all.map((t) => { const b = t.getBoundingClientRect(); return [b.left, b.top, b.right, b.bottom].map(Math.round); }));
    const check = async (columns) => {
      const [total, ...tiles] = await places();
      expect(new Set(tiles.map((t) => t[0])).size).toBe(columns);
      expect(Math.max(...tiles.map((t) => t[2]))).toBe(total[2]);
      for (const t of tiles) {
        // Right below another tile, whatever stands beside it.
        const above = [total, ...tiles].filter((o) => o[3] <= t[1] && o[0] <= t[0] && o[2] >= t[2]);
        expect(t[1] - Math.max(...above.map((o) => o[3]))).toBeLessThanOrEqual(17);
      }
      return tiles;
    };
    await check(4);
    await page.setViewportSize({ width: 1280, height: 800 });
    await expect.poll(async () => new Set((await places()).slice(1).map((t) => t[0])).size).toBe(2);
    await check(2);
    await page.setViewportSize({ width: 390, height: 844 });
    await expect.poll(async () => new Set((await places()).slice(1).map((t) => t[0])).size).toBe(1);
    const tops = (await check(1)).map((t) => t[1]);
    expect(tops).toEqual([...tops].sort((a, b) => a - b));
  });

  test("a project chooses the colours of its pages, light and dark", async ({ platform }) => {
    const page = await platform.visit({ colorScheme: "dark" });
    await page.goto("/");
    // Already before signing in.
    await expect(page.locator("html")).toHaveAttribute("data-farben", "violett");
    const ground = () => page.evaluate(() => getComputedStyle(document.body).backgroundColor);
    expect(await ground()).toBe("rgb(24, 21, 30)");
    await page.emulateMedia({ colorScheme: "light" });
    expect(await ground()).toBe("rgb(248, 246, 251)");
  });
});

test.describe("with many bars", () => {
  test.use({ changed: [[["berichte/regionen.yaml", "zeilen: [region]", "zeilen: [region, produkt, monat]"], ["berichte/regionen.yaml", /aufriss:.*/, "aufriss: [gruppe]"]], { option: true }] });

  test("many bars scroll within their tile and the axis stays", async ({ platform }) => {
    const page = await platform.signIn("anna");
    const box = page.locator(".kachel .flaeche");
    await expect(box.locator("path[data-reihe]")).toHaveCount(24);
    const axis = async () => { const [a, b] = [await box.locator(".achse text").first().boundingBox(), await box.boundingBox()]; return Math.round(b.y + b.height - a.y); };
    const before = await axis();
    expect(before).toBeLessThan(40);
    await box.evaluate((b) => { b.scrollTop = 150; });
    await expect.poll(axis).toBe(before);
  });
});

test("a chart is read and followed with the keyboard", async ({ platform }) => {
  const page = await platform.signIn("anna", "#bericht/regionen");
  await page.locator("#inhalt svg").focus();
  await page.keyboard.press("ArrowRight");
  await expect(page.locator("#wert")).toContainText("3.000,00");
  await page.keyboard.press("ArrowRight");
  await expect(page.locator("#wert")).toContainText("6.000,00");
  await page.keyboard.press("Enter");
  await expectRows(page, [["Süd", "6.000,00"]]);
  // The reader chooses another chart, or none.
  await page.getByLabel("Diagramm").selectOption("Nur Tabelle");
  await expect(page.locator("#inhalt svg")).toHaveCount(0);
  await expectRows(page, [["Süd", "6.000,00"]]);
});

test.describe("with a limit", () => {
  test.use({ changed: [["berichte/regionen.yaml", "zeilen: [region]", "zeilen: [produktname]\nsortierung: {nach: umsatz, hoechstens: 2}"]] });

  test("what a limit leaves out stands in the table and not in the chart", async ({ platform }) => {
    const page = await platform.signIn("anna", "#bericht/regionen");
    await expectRows(page, [["Lauch", "3.600,00"], ["Karotte", "2.700,00"], ["Übrige (2)", "2.700,00"]]);
    await expect(page.locator("#inhalt path[data-reihe]")).toHaveCount(2);
    await expect(page.locator(".diagramme")).toContainText("Ohne „Übrige (2)“");
  });
});

test("axes and large numbers leave out what only takes room", async ({ platform }) => {
  const page = await platform.signIn("anna");
  const ends = (low, high) => page.evaluate(([l, h]) => { const t = ticksOf(l, h); return [t[0], t.at(-1)]; }, [low, high]);
  expect(await ends(-6.66, 610_244)).toEqual([0, 800_000]);
  expect(await ends(-610_244, 6.66)).toEqual([-800_000, 0]);
  expect(await ends(-80_000, 650_000)).toEqual([-200_000, 800_000]);
  expect(await page.evaluate(() => [short("18.909.762,12", false), short("18.909.762,12", true)])).toEqual(["18.909.762", "18.909.762,12"]);
});

test("on a phone the menu opens and closes", async ({ platform }) => {
  const page = await platform.signIn("anna", "#uebersicht/vertrieb", { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  const link = page.getByRole("link", { name: "Umsatzplan" });
  await expect(link).toBeHidden();
  await page.getByRole("button", { name: "Menü" }).tap();
  await link.tap();
  await expect(page.locator("#titel")).toHaveText("Umsatzplan");
  await expect(link).toBeHidden();
  // Only tables scroll sideways, never the page.
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
});

test("an address that leads nowhere says so and leaves the way to the other pages", async ({ platform }) => {
  // The second one was cut off, perhaps by a mail program.
  for (const hash of ["#bericht/gibtsnicht", "#bericht/%E0%A4%A"]) {
    const page = await platform.signIn("anna", hash);
    await expect(page.locator("#meldung")).toHaveClass("fehler");
    await page.locator("#inhalt").getByRole("link", { name: "Vertrieb" }).click();
    await expect(page.locator(".kachel dd").first()).toHaveText("9.000,00");
  }
});
