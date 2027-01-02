"use strict";

const { test, expect, expectRows, fillLogin, rows } = require("./platform");

const own = (page) => page.locator("dialog").getByLabel(/Dein eigenes Passwort/);

test("an administrator creates a user, changes their roles and deletes them", async ({ platform }) => {
  const page = await platform.signIn("adam");
  await page.getByRole("link", { name: "Verwaltung" }).click();
  await expect(page.locator(".lage")).toContainText(/in Ordnung|Aufmerksamkeit/);
  await page.getByRole("link", { name: "Nutzer und Rollen" }).click();
  await expect(rows(page).filter({ hasText: "adam" })).toContainText("das bist du");

  await page.getByRole("button", { name: "Nutzer anlegen" }).click();
  const dialog = page.locator("dialog");
  await dialog.getByLabel("Name").fill("eva");
  await dialog.getByRole("checkbox", { name: "nord" }).check();
  await own(page).fill("nicht das richtige");
  await dialog.getByRole("button", { name: "Anlegen" }).click();
  // What was typed stays, apart from the password.
  await expect(dialog.getByRole("alert")).toHaveText("Dein Passwort stimmt nicht.");
  await expect(dialog.getByLabel("Name")).toHaveValue("eva");
  await own(page).fill(platform.passwords.adam);
  await dialog.getByRole("button", { name: "Anlegen" }).click();
  const password = await dialog.locator("output").textContent();
  await dialog.getByRole("button", { name: "Fertig" }).click();
  await expect(page.locator("#meldung")).toHaveText("'eva' ist angelegt.");
  await expect(page.locator("body")).not.toContainText(password);

  const other = await platform.visit();
  await other.goto("/#bericht/regionen");
  await fillLogin(other, "eva", password);
  await expectRows(other, [["Nord", "3.000,00"]]);
  await expect(other.getByRole("link", { name: "Verwaltung" })).toBeHidden();

  await page.getByRole("button", { name: "Rollen von eva ändern" }).click();
  await expect(dialog.getByRole("checkbox", { name: "nord" })).toBeChecked();
  await dialog.getByRole("checkbox", { name: "nord" }).uncheck();
  await dialog.getByRole("checkbox", { name: "planer" }).check();
  await own(page).fill(platform.passwords.adam);
  await dialog.getByRole("button", { name: "Ändern" }).click();
  await expect(page.locator("#meldung")).toHaveText("Die Rollen von 'eva' sind geändert.");
  await other.reload();
  await expectRows(other, [["Nord", "3.000,00"], ["Süd", "6.000,00"]]);

  await page.getByRole("button", { name: "eva löschen" }).click();
  await dialog.getByRole("button", { name: "Abbrechen" }).click();
  await expect(rows(page).filter({ hasText: "eva" })).toHaveCount(1);
  await page.getByRole("button", { name: "eva löschen" }).click();
  await own(page).fill(platform.passwords.adam);
  await dialog.getByRole("button", { name: "Löschen" }).click();
  await expect(page.locator("#meldung")).toHaveText("'eva' ist gelöscht.");
  await other.reload();
  await expect(other.locator("#titel")).toHaveText("Anmelden");
  await page.goto("/#protokoll/rechte");
  await expect(rows(page).first()).toContainText("Nutzer 'eva' gelöscht");
});

test("a click on a name shows what the person may and why", async ({ platform }) => {
  const page = await platform.signIn("adam", "#verwaltung/nutzer");
  await page.getByRole("link", { name: "nora" }).click();
  const content = page.locator("#inhalt");
  await expect(content).toContainText("Was nora darf");
  const row = (text) => rows(page).filter({ hasText: text });
  await expect(row("Umsatz nach Produkt")).toContainText("nur ein Teil der Zeilen");
  await expect(row("Umsatz nach Produkt")).toContainText("Region: Nord (Rolle nord)");
  await expect(row("Umsatz nach Produkt")).toContainText("Margenquote (%): wird aus Verborgenem berechnet. Das verbirgt die Rolle nord");
  await expect(row("Umsatzplan").getByRole("cell").nth(1)).toHaveText("nein");
  await expect(row("Daten laden")).toContainText("Keine Rolle erlaubt es");
  await page.getByRole("link", { name: "Zurück zu allen Nutzern" }).click();
  await page.getByRole("link", { name: "adam" }).click();
  await expect(content).toContainText("Die Rolle alles erlaubt alles");
});

test("nobody else gets into the administration", async ({ platform }) => {
  const page = await platform.signIn("lea");
  await expect(page.getByRole("link", { name: "Verwaltung" })).toBeHidden();
  await page.goto("/#verwaltung/nutzer");
  await expect(page.locator("#meldung")).toHaveClass("fehler");
  await expect(page.locator("#inhalt")).not.toContainText("adam");
});

test("without backups the page says how to get them", async ({ platform }) => {
  const page = await platform.signIn("adam", "#verwaltung/sicherungen");
  await expect(page.locator("#inhalt")).toContainText("Es wird nichts gesichert.");
  await page.goto("/#verwaltung/gibtesnicht");
  await expect(page.locator("#meldung")).toContainText("gibt es in der Verwaltung nicht");
});

test.describe("on a server for tests", () => {
  test.use({ before: ["transport", "PROJEKT", "--freigeber", "adam"], args: ["--sicherungen", "PROJEKT-sicherungen"] });

  test("who may release changes nobody, and sees the backups", async ({ platform }) => {
    const page = await platform.signIn("adam", "#verwaltung/nutzer");
    await expect(page.locator("#inhalt")).toContainText("Du darfst auf diesem Server Stände freigeben.");
    await expect(page.getByRole("button", { name: "Nutzer anlegen" })).toBeDisabled();
    await page.getByRole("link", { name: "Ausgelieferte Stände" }).click();
    await expect(page.locator("#inhalt")).toContainText("Freigeben dürfen hier: adam");
    await page.getByRole("link", { name: "Sicherungen" }).click();
    await expect(page.locator("#inhalt pre")).toContainText("jssdb app wiederherstellen");
  });
});

test.describe("with the package for Linux", () => {
  test.use({ env: { JSSDB_SERVER: "1" }, args: ["--sicherungen", "PROJEKT-sicherungen"] });

  test("the pages name its commands, with the project", async ({ platform }) => {
    const name = platform.project.split(/[\\/]/).at(-1);
    const page = await platform.signIn("adam", "#verwaltung/zustand");
    await expect(page.locator("#inhalt")).toContainText(`jssdb-server app quelle ${name}`);
    await expect(page.locator("#inhalt")).not.toContainText("jssdb app");
    await page.goto("/#verwaltung/sicherungen");
    await expect(page.locator("#inhalt pre")).toContainText("jssdb-server app wiederherstellen");
    await expect(page.locator("#inhalt")).toContainText(`/etc/jssdb/${name}.conf`);
  });
});
