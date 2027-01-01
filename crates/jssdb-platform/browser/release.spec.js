"use strict";

const { test, expect } = require("./platform");
const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");

test.use({ args: ["--sicherungen", "PROJEKT-sicherungen"], before: ["transport", "PROJEKT", "--freigeber", "lea"] });

test("somebody else releases what was shipped", async ({ platform }) => {
  const { binary, project, url, passwords } = platform;
  const at = `${project}-pc`;
  const git = (...args) => execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", ...args], { cwd: at });
  const ship = () => {
    git("add", ".");
    git("commit", "-qm", "Stand");
    const run = (...more) => execFileSync(binary, ["app", "ausliefern", at, url, "--nutzer", "adam", ...more], { encoding: "utf8", env: { ...process.env, JSSDB_PASSWORT: passwords.adam } });
    run("--ja", /--ja (\w+)/.exec(run())[1]);
  };
  fs.cpSync(project, at, { recursive: true, filter: (f) => !["datenbank", "zugang", "daten"].includes(path.relative(project, f)) });
  git("init", "-q");
  ship();

  const adam = await platform.signIn("adam", "#freigabe/alles");
  await expect(adam.locator("#inhalt")).toContainText("Freigeben dürfen hier nur: lea");
  const anna = await platform.signIn("anna");
  await expect(anna.getByRole("link", { name: "Freigabe" })).toBeHidden();

  const lea = await platform.signIn("lea");
  await lea.getByRole("link", { name: "Freigabe" }).click();
  await expect(lea.locator("#inhalt")).toContainText("ausgeliefert von adam");
  await expect(lea.locator("#inhalt")).toContainText("bisher nichts freigegeben. Alles darin");
  // Something else comes while she looks at it.
  fs.writeFileSync(path.join(at, "zusatz.sql"), "SELECT 1\n");
  ship();
  await lea.getByRole("button", { name: "Diesen Stand freigeben" }).click();
  await expect(lea.locator("#meldung")).toContainText("jemand etwas anderes ausgeliefert");
  await lea.reload();
  await lea.getByRole("button", { name: "Diesen Stand freigeben" }).click();
  await expect(lea.locator("#inhalt")).toContainText("Freigegeben von lea");
  const [file] = await Promise.all([lea.waitForEvent("download"), lea.getByRole("link", { name: "Freigabe herunterladen" }).click()]);
  expect(file.suggestedFilename()).toMatch(/^freigabe-\w+\.json$/);
  expect(JSON.parse(fs.readFileSync(await file.path(), "utf8"))).toHaveProperty("unterschrift");

  fs.writeFileSync(path.join(at, "zusatz.sql"), "SELECT 2\n");
  ship();
  await lea.reload();
  await expect(lea.locator("#inhalt pre")).toHaveText("zusatz.sql: geändert - SELECT 1 + SELECT 2");
  if (process.env.BILD) await lea.screenshot({ path: process.env.BILD });
});
