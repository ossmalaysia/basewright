#!/usr/bin/env node
"use strict";
const { spawn } = require("child_process");
const { ensure } = require("../lib.js");

ensure().then(
  (bin) => {
    const child = spawn(bin, process.argv.slice(2), { stdio: "inherit" });
    for (const sig of ["SIGINT", "SIGTERM", "SIGHUP"]) process.on(sig, () => child.kill(sig));
    child.on("error", (e) => {
      console.error(`basewright: cannot start ${bin}: ${e.message}`);
      process.exit(1);
    });
    child.on("exit", (code, signal) => process.exit(signal ? 1 : code ?? 1));
  },
  (e) => {
    console.error(`basewright: ${e.message}`);
    console.error("basewright: could not get the Basewright program. Check your connection, or download it from https://github.com/ossmalaysia/basewright/releases");
    process.exit(1);
  },
);
