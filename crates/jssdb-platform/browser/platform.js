"use strict";

const { test: base, expect } = require("playwright/test");
const { execFileSync, spawn } = require("node:child_process");
const { once } = require("node:events");
const fs = require("node:fs");
const path = require("node:path");
const readline = require("node:readline");

const test = base.extend({
  /** More arguments for the server, and a command to run before it starts. PROJEKT stands for the folder. */
  args: [[], { option: true }],
  before: [[], { option: true }],
  /** More variables of the environment for the server. */
  env: [{}, { option: true }],
  /** What to change in files of the model after the last run: the file, what stands there and what shall. */
  changed: [[], { option: true }],

  /** A running platform with a loaded project that belongs to this test alone. */
  platform: async ({ browser, args, before, changed, env }, use, info) => {
    const { binary, root, project: template, passwords } = JSON.parse(process.env.JSSDB_BROWSER_TESTS);
    const project = path.join(root, info.testId);
    fs.cpSync(template, project, { recursive: true });
    const named = (all) => all.map((a) => a.replace("PROJEKT", project));
    if (before.length) execFileSync(binary, ["app", ...named(before)]);
    for (const [file, from, to] of changed) {
      const at = path.join(project, file);
      fs.mkdirSync(path.dirname(at), { recursive: true });
      // An empty text begins every file, also one that is not there yet.
      fs.writeFileSync(at, (fs.existsSync(at) ? fs.readFileSync(at, "utf8") : "").replace(from, to));
    }
    const server = spawn(binary, ["app", "starten", project, "--port", "0", "--ohne-versionshinweis", ...named(args)], { stdio: ["ignore", "pipe", "inherit"], env: { ...process.env, ...env } });
    const ended = once(server, "exit");
    const lines = readline.createInterface({ input: server.stdout });
    const [first] = await Promise.race([once(lines, "line"), ended.then(([code]) => { throw new Error(`the platform ended with ${code}`); })]);
    const url = /https?:\/\/\S+/.exec(first)[0];
    const problems = [];
    const contexts = [];
    /** A browser of its own, so several people can work at once. */
    const visit = async (options = {}) => {
      const context = await browser.newContext({ ...info.project.use, ...options, baseURL: url });
      contexts.push(context);
      const page = await context.newPage();
      page.on("pageerror", (e) => problems.push(e.message));
      return page;
    };
    const signIn = async (name, hash = "", options = {}) => {
      const page = await visit(options);
      await page.goto(`/${hash}`);
      await fillLogin(page, name, passwords[name]);
      await expect(page.locator("#nutzer")).toHaveText(name);
      return page;
    };
    await use({ binary, project, url, passwords, visit, signIn });
    await Promise.all(contexts.map((c) => c.close()));
    server.kill();
    await ended;
    expect(problems, "errors in the scripts of the page").toEqual([]);
  },
});

async function fillLogin(page, name, password) {
  await page.getByLabel("Name").fill(name);
  await page.getByLabel("Passwort").fill(password);
  await page.getByRole("button", { name: "Anmelden" }).click();
}

/** The rows of a table as texts. */
const rows = (page) => page.locator("#inhalt table tbody tr");

/** Expect a table with exactly these rows, each given as its cells. */
const expectRows = async (page, expected) =>
  expect.poll(() => rows(page).evaluateAll((all) => all.map((row) => [...row.cells].map((c) => c.textContent.trim())))).toEqual(expected);

/** Open the filter of a Merkmal in the box of a report. */
async function filter(page, label, value) {
  const line = page.locator("#aktionen .merkmal").filter({ has: page.locator("strong", { hasText: label }) });
  await line.locator("summary").click();
  await line.getByRole("checkbox", { name: value }).check();
  await line.getByRole("button", { name: "Anwenden" }).click();
}

module.exports = { test, expect, fillLogin, rows, expectRows, filter };
