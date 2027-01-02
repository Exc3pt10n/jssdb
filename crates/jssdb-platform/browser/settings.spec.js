"use strict";

const http = require("node:http");
const { test, expect, rows } = require("./platform");

/** Another computer that lets in who knows the secret. */
async function other(secret) {
  const heard = [];
  const server = http.createServer((request, answer) => {
    let body = "";
    request.on("data", (d) => { body += d; });
    request.on("end", () => {
      heard.push(body);
      answer.writeHead(`${request.url} ${request.headers.authorization}`.includes(secret) ? 200 : 401, { "Content-Type": "application/json" }).end("[]");
    });
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  return { url: `http://127.0.0.1:${server.address().port}`, heard, close: () => server.close() };
}

const own = (page) => page.locator("dialog").getByLabel(/Dein eigenes Passwort/);

test("a source is set up, gets a new password and is deleted", async ({ platform }) => {
  const shop = await other("geheim");
  const page = await platform.signIn("adam", "#verwaltung/quellen");
  const dialog = page.locator("dialog");
  await page.getByRole("button", { name: "Quelle einrichten" }).click();
  await dialog.getByLabel("Name im Modell").fill("shop");
  await expect(dialog.getByText("Nur für REST")).toBeHidden();
  await dialog.getByLabel("Adresse, ohne Passwort").fill(`rest:${shop.url}/api`);
  await expect(dialog.getByText("Nur für REST")).toBeVisible();
  await dialog.getByLabel("Passwort oder Geheimnis der Quelle").fill("falsch");
  await own(page).fill(platform.passwords.adam);
  await dialog.getByRole("button", { name: "Ausprobieren und speichern" }).click();
  await expect(dialog.getByRole("alert")).toContainText("Gespeichert ist nichts.");
  await dialog.getByLabel("Passwort oder Geheimnis der Quelle").fill("geheim");
  await own(page).fill(platform.passwords.adam);
  await dialog.getByRole("button", { name: "Ausprobieren und speichern" }).click();
  await expect(page.locator("#meldung")).toContainText("'shop' ist eingerichtet");
  await expect(rows(page)).toContainText("mit Passwort");
  await expect(page.locator("body")).not.toContainText("geheim");

  await page.getByRole("button", { name: "shop ändern" }).click();
  await expect(dialog.getByLabel("Passwort oder Geheimnis der Quelle")).toHaveValue("");
  await dialog.getByRole("button", { name: "Abbrechen" }).click();
  await page.getByRole("button", { name: "Neues Passwort für shop" }).click();
  await dialog.getByLabel("Neues Passwort oder Geheimnis der Quelle").fill("geheim 2");
  await own(page).fill(platform.passwords.adam);
  await dialog.getByRole("button", { name: "Ausprobieren und speichern" }).click();
  await expect(page.locator("#meldung")).toContainText("'shop' hat ein neues Passwort");
  await page.getByRole("button", { name: "shop löschen" }).click();
  await own(page).fill(platform.passwords.adam);
  await dialog.getByRole("button", { name: "Löschen" }).click();
  await expect(page.locator("#inhalt")).toContainText("Noch ist keine Quelle eingerichtet.");
  shop.close();
});

test("messages go to a channel after a trial", async ({ platform }) => {
  const teams = await other("/kanal");
  const page = await platform.signIn("adam", "#verwaltung/nachrichten");
  const dialog = page.locator("dialog");
  await expect(page.locator("#inhalt")).toContainText("Noch bekommt niemand eine Nachricht");
  await page.getByRole("button", { name: "Mail einrichten" }).click();
  await expect(dialog.getByLabel("Mailserver", { exact: false }).first()).toBeVisible();
  await dialog.getByRole("button", { name: "Abbrechen" }).click();
  await page.getByRole("button", { name: "Kanal in Teams einrichten" }).click();
  await dialog.getByLabel(/^Name/).fill("it");
  await dialog.getByLabel(/^Adresse des Webhooks/).fill(`${teams.url}/kanal`);
  await own(page).fill(platform.passwords.adam);
  await dialog.getByRole("button", { name: "Probe schicken und speichern" }).click();
  await expect(rows(page)).toContainText("Teams");
  expect(teams.heard.join()).toContain("Diese Nachricht ist eine Probe");
  await expect(page.locator("body")).not.toContainText(teams.url);
  teams.close();
});

test("the state shows how an update went", async ({ platform }) => {
  // Without the package for Linux there is nobody who could install one.
  const page = await platform.signIn("adam", "#verwaltung/zustand");
  await page.route("**/api/verwaltung/zustand*", async (route) => {
    const answer = await route.fetch();
    const now = { ...(await answer.json()), neuer: ["9.9.9", "https://example.test/"], update: { erlaubt: true, zustand: "fehler", zeit: "gestern", text: "Nichts ist geändert" } };
    await route.fulfill({ response: answer, json: now });
  });
  await page.reload();
  await expect(page.locator("#inhalt")).toContainText("Nichts ist geändert");
  await page.getByRole("button", { name: "Update einspielen" }).click();
  await own(page).fill(platform.passwords.adam);
  await page.locator("dialog").getByRole("button", { name: "Einspielen" }).click();
  await expect(page.locator("dialog").getByRole("alert")).toContainText("mit dem Setup oder dem Linux-Paket");
});
