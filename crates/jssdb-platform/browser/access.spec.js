"use strict";

const { test, expect, expectRows, fillLogin } = require("./platform");

test("nobody sees anything before signing in", async ({ platform }) => {
  const page = await platform.visit();
  await page.goto("/#bericht/regionen");
  await expect(page.locator("#titel")).toHaveText("Anmelden");
  await expect(page.getByRole("link", { name: "Vertrieb" })).toBeHidden();
  expect((await page.request.get("/api/bericht?name=regionen")).status()).toBe(401);
  await fillLogin(page, "anna", "falsch-falsch");
  await expect(page.locator("#meldung")).toHaveClass("fehler");
  // After signing in, people are where they wanted to go.
  await fillLogin(page, "anna", platform.passwords.anna);
  await expectRows(page, [["Nord", "3.000,00"], ["Süd", "6.000,00"]]);

  await page.getByRole("button", { name: "Abmelden" }).click();
  await expect(page.locator("#titel")).toHaveText("Anmelden");
  await expect(page.locator("body")).not.toContainText("3.000,00");
  await page.reload();
  await expect(page.locator("#titel")).toHaveText("Anmelden");
});

test("people change their password", async ({ platform }) => {
  const page = await platform.signIn("anna");
  await page.getByRole("button", { name: "Passwort ändern" }).click();
  await page.getByLabel("Altes Passwort").fill(platform.passwords.anna);
  await page.getByLabel("Neues Passwort, mindestens 12 Zeichen").fill("ganz neues Passwort");
  await page.getByLabel("Neues Passwort noch einmal").fill("ganz anderes Passwort");
  await page.getByRole("button", { name: "Ändern", exact: true }).click();
  await expect(page.locator("#meldung")).toHaveText("Die neuen Passwörter sind verschieden.");
  await page.getByLabel("Neues Passwort noch einmal").fill("ganz neues Passwort");
  await page.getByRole("button", { name: "Ändern", exact: true }).click();
  await expect(page.locator("#meldung")).toHaveText("Das Passwort ist geändert.");
  await page.getByRole("button", { name: "Abmelden" }).click();
  await fillLogin(page, "anna", platform.passwords.anna);
  await expect(page.locator("#meldung")).toHaveClass("fehler");
  await fillLogin(page, "anna", "ganz neues Passwort");
  await expect(page.locator("#nutzer")).toHaveText("anna");
});

test("a limited role sees neither hidden rows nor hidden figures, on no page and in no answer", async ({ platform }) => {
  const page = await platform.signIn("nora");
  const answers = [];
  await page.route("**/api/**", async (route) => {
    const answer = await route.fetch();
    answers.push(await answer.text());
    await route.fulfill({ response: answer });
  });

  await page.goto("/#uebersicht/vertrieb");
  await page.reload();
  await expect(page.locator(".kachel dd")).toHaveText(["3.000,00"]);
  await expect(page.locator(".kachel table tbody tr").first()).toContainText("900,00");
  await page.goto("/#bericht/produkte_bericht");
  await expectRows(page, [["Gemüse", "K Karotte", "900,00"], ["Gemüse", "L Lauch", "1.200,00"], ["Obst", "A Apfel", "300,00"], ["Obst", "B Birne", "600,00"]]);
  await page.getByText("Aufteilen, filtern und sortieren").click();
  const region = page.locator("#aktionen .merkmal").filter({ has: page.locator("strong", { hasText: "Region" }) });
  await region.locator("summary").click();
  await expect(region.getByRole("checkbox")).toHaveCount(1);
  await page.goto("/#planung/umsatzplan");
  await expect(page.getByLabel("Plan Summe, Summe, Summe")).not.toBeEditable();
  await expect(page.locator("#inhalt tbody tr")).toHaveCount(5);

  // Asking the server directly gives no more than the page does.
  for (const path of ["bericht?name=produkte_bericht", "gesamt?name=produkte_bericht", "export?name=produkte_bericht&format=csv", "werte?name=produkte_bericht&merkmal=region", "app"]) {
    const answer = await page.request.get(`/api/${path}`);
    expect(answer.ok(), path).toBe(true);
    answers.push(await answer.text());
  }
  const all = answers.join("\n");
  expect(all).toContain("Nord");
  expect(all).not.toMatch(/Süd|marge|270,00/i);

  // Nor does it get what belongs to others.
  await expect(page.getByRole("link", { name: "Ladeläufe" })).toBeHidden();
  await expect(page.getByRole("button", { name: "Modell und Daten laden" })).toBeHidden();
  for (const path of ["laeufe", "protokoll?art=alle"]) expect((await page.request.get(`/api/${path}`)).status(), path).toBe(403);
  await page.goto("/#laeufe/alle");
  await expect(page.locator("#meldung")).toHaveClass("fehler");
  // Pages that wait for an answer now would report that it never came.
  await page.unrouteAll({ behavior: "wait" });
});

test("who runs the platform sees that there is a newer version", async ({ platform }) => {
  const newer = ["9.8.7", "https://github.com/Exc3pt10n/jssdb/releases/tag/v9.8.7"];
  const page = await platform.signIn("adam");
  const link = page.locator("#neuer a");
  await expect(link).toBeHidden();
  // The tests do not ask GitHub, so the answer of the server gets what it would say.
  await page.route("**/api/app?*", async (route) => {
    const response = await route.fetch();
    const app = await response.json();
    expect(app.neuer).toBeNull();
    await route.fulfill({ response, json: { ...app, neuer: newer } });
  });
  await page.reload();
  await expect(link).toHaveText("JSSDB 9.8.7 ist da");
  await expect(link).toHaveAttribute("href", newer[1]);
  await page.unrouteAll({ behavior: "wait" });
});
