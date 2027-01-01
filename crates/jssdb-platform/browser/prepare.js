"use strict";

// Loads the project once. Every test gets a copy of it with a server of its own.

const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const USERS = { anna: "planer", ben: "planer", lea: "leitung", nora: "nord", bo: "bringer", adam: "alles" };

module.exports = () => {
  const binary = path.resolve(process.env.JSSDB ?? path.join(__dirname, "../../../target/debug", process.platform === "win32" ? "jssdb.exe" : "jssdb"));
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "jssdb-browser-"));
  const project = path.join(root, "vorlage");
  fs.cpSync(path.join(__dirname, "project"), project, { recursive: true });
  const app = (...args) => execFileSync(binary, ["app", ...args], { encoding: "utf8" });
  app("ausfuehren", project);
  const passwords = {};
  for (const [name, role] of Object.entries(USERS)) passwords[name] = /Passwort: (\S+)/.exec(app("nutzer", project, name, "--rollen", role))[1];
  process.env.JSSDB_BROWSER_TESTS = JSON.stringify({ binary, root, project, passwords });
  return () => fs.rmSync(root, { recursive: true, force: true, maxRetries: 5 });
};
