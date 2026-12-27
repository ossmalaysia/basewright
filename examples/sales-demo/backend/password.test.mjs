import test from "node:test";
import assert from "node:assert/strict";
import { blocksPassword } from "./password.mjs";

for (const path of [
  "/api/v1/account/password", "/api/v1/account/password/", "//api//v1//account//password",
  "/API/V1/ACCOUNT/PASSWORD", "/%61pi/v%31/acc%6funt/%70assword", "/api/v1/account/password?x=1",
]) {
  test("Block " + path, () => assert.equal(blocksPassword(path), true));
}

for (const path of [
  "/api/v1/account", "/api/v1/users/x/password", "/api/v1/records/Account/password",
  "/api/v1/account/%2570assword", "/api/v1/account%2Fpassword", "/api/v1/account/%70ass%ZZword",
]) {
  test("Pass " + path, () => assert.equal(blocksPassword(path), false));
}
