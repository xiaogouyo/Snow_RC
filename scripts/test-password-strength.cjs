const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const context = { document: {querySelectorAll: () => []}, TextEncoder };
vm.runInNewContext(fs.readFileSync(require.resolve("../web/assets/password-strength.js"), "utf8"), context);
for (const [password, grade] of require("../tests/password-strength.json")) {
  assert.equal(context.assessNewPassword(password), grade);
}
assert.equal(context.assessNewPassword("山".repeat(43)), "TooLong");
console.log("Web password strength fixtures passed.");
