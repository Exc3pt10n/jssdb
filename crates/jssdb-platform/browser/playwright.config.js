"use strict";

const { defineConfig } = require("playwright/test");

module.exports = defineConfig({
  testDir: __dirname,
  globalSetup: require.resolve("./prepare.js"),
  outputDir: "results",
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  // A test that passes only sometimes is a bug, in the test or in the page.
  retries: 0,
  timeout: 30_000,
  // Open pages look for something new every three seconds.
  expect: { timeout: 10_000 },
  reporter: "list",
  use: { actionTimeout: 10_000, browserName: "chromium", locale: "de-DE", viewport: { width: 1280, height: 800 } },
});
