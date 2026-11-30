"use strict";

// Keep these rules in step with src/password.rs. Passwords stay in the form.
function assessNewPassword(password) {
  if (new TextEncoder().encode(password).length > 128) return "TooLong";
  const value = password.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "");
  const folded = value.replace(/[A-Z]/g, c => c.toLowerCase());
  const chars = Array.from(folded);
  const n = chars.length;
  if (n < 8) return "TooShort";
  const unique = new Set(chars).size;
  const stem = folded.replace(/^[\x21-\x40\x5b-\x60\x7b-\x7e]+|[\x21-\x40\x5b-\x60\x7b-\x7e]+$/g, "");
  const common = ["password", "passw0rd", "p@ssword", "p@ssw0rd", "admin", "administrator", "snowrc",
    "qwerty", "qwertyuiop", "abc", "abcdef", "letmein", "welcome", "iloveyou"].includes(stem);
  const reverse = [...chars].reverse().join("");
  const sequence = ["01234567890123456789", "abcdefghijklmnopqrstuvwxyz", "qwertyuiop", "asdfghjkl", "zxcvbnm", "1qaz2wsx3edc4rfv"]
    .some(row => row.includes(folded) || row.includes(reverse));
  if (unique < 5 || common || sequence) return "Low";
  for (let period = 1; period <= n / 2; period++) {
    if (chars.slice(period).every((c, i) => c === chars[i])) return "Low";
  }
  const groups = new Set();
  for (const c of value) {
    if (/\p{White_Space}/u.test(c)) continue;
    if (/[a-z]/.test(c)) groups.add("lower");
    else if (/[A-Z]/.test(c)) groups.add("upper");
    else if (/[0-9]/.test(c)) groups.add("number");
    else if (/[\x21-\x2f\x3a-\x40\x5b-\x60\x7b-\x7e]/.test(c)) groups.add("symbol");
    else groups.add("other");
  }
  if ((n >= 12 && groups.size >= 3 && unique >= 8) || (n >= 20 && unique >= 10)) return "High";
  if (groups.size >= 2 || (n >= 14 && unique >= 8)) return "Medium";
  return "Low";
}

for (const field of document.querySelectorAll("[data-new-password]")) {
  const output = document.getElementById("password-strength");
  const confirm = field.form.elements.namedItem("confirm_password");
  function refresh() {
    const grade = assessNewPassword(field.value);
    const label = grade === "Medium" ? "中" : grade === "High" ? "高" : "低";
    const error = {
      TooShort: "密码至少需要 8 个字符，首尾空白不计入长度。",
      TooLong: "密码最多 128 字节，请缩短后重试。",
      Low: "请增加长度或混合字母、数字和符号，避开常见组合。"
    }[grade] || "";
    const binding = field.dataset.binding === "true";
    field.setCustomValidity(binding || !field.value ? "" : error);
    if (confirm) confirm.setCustomValidity(confirm.value && confirm.value !== field.value ? "两次输入的密码不一致。" : "");
    output.dataset.grade = field.value ? label : "";
    output.textContent = field.value ? "密码强度：" + label + (error && !binding ? " · " + error : "") : "";
  }
  field.addEventListener("input", refresh);
  confirm?.addEventListener("input", refresh);
  window.addEventListener("pageshow", refresh);
  field.form.addEventListener("submit", event => {
    refresh();
    if (!field.form.reportValidity()) event.preventDefault();
  });
  refresh();
}
