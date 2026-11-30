"use strict";
(() => {
  const $ = id => document.getElementById(id);
  const status = $("status"), form = $("account-form");
  let capabilities = { email_registration: false, qq_login: false };
  let ticket = "", binding = false, busy = false, sending = false, retryAt = 0, deadline = 0, timer;
  const notice = (message, error = false) => { status.textContent = message; status.classList.toggle("error", error); };
  const sync = () => {
    const seconds = Math.max(0, Math.ceil((retryAt - Date.now()) / 1000));
    $("send-code").disabled = !capabilities.email_registration || sending || seconds > 0 || busy;
    $("send-code").textContent = sending ? "发送中…" : seconds ? `${seconds} 秒后重试` : "发送验证码";
    $("submit").disabled = busy || !capabilities.email_registration;
    $("qq").disabled = busy || !capabilities.qq_login || !!ticket;
    $("qq").textContent = ticket ? "等待 QQ 授权…" : capabilities.qq_login ? "QQ 账号登录" : "QQ 登录暂未开通";
    $("qq").hidden = binding;
    $("skip").hidden = !binding;
    $("skip").disabled = busy;
    $("cancel-qq").hidden = !ticket;
    $("cancel-qq").disabled = busy;
  };
  async function api(path, body) {
    const response = await fetch(path, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body), cache: "no-store", signal: AbortSignal.timeout(18000) });
    let data;
    try { data = await response.json(); } catch { throw new Error("账号服务暂时不可用，请稍后重试。"); }
    if (!response.ok) throw new Error(data.error || "操作未完成，请稍后重试。");
    return data;
  }
  function cancel() {
    ticket = ""; binding = false; clearTimeout(timer); $("password").value = ""; $("code").value = "";
    $("title").textContent = "创建 SnowRC 账号"; $("subtitle").textContent = "一个账号，连接你的所有设备。";
    $("password-label").textContent = "密码"; $("password").required = true; $("password").placeholder = "设置登录密码";
    $("password-help").textContent = "至少 8 个字符，强度达到中或高即可。";
    $("password").minLength = 8;
    delete $("password").dataset.binding;
    $("password").dispatchEvent(new Event("input"));
    $("submit").textContent = "注册账号"; sync();
  }
  function complete(data) {
    const address = typeof data.email === "string" && !data.email.startsWith("qq:") ? data.email : "QQ 账号";
    // This page does not persist device credentials or turn a browser into a remote controller.
    cancel(); notice(`${address} 授权完成。请返回或打开 SnowRC 客户端，使用 QQ 登录管理设备。`);
  }
  async function poll() {
    if (!ticket) return;
    if (Date.now() > deadline) { cancel(); notice("QQ 授权已超时，请重新尝试。", true); return; }
    const current = ticket;
    try {
      const data = await api("/v1/auth/qq/poll", { ticket: current });
      if (current !== ticket) return;
      if (data.status === "waiting") { timer = setTimeout(poll, 3000); return; }
      if (data.status === "complete") { complete(data); return; }
      if (data.status !== "bind_required") throw new Error("QQ 授权响应异常。");
      binding = true; $("title").textContent = "绑定邮箱";
      $("subtitle").textContent = "QQ 已授权，可以绑定任意支持的邮箱，也可以跳过。";
      $("password-label").textContent = "密码（新邮箱可留空）"; $("password").required = false;
      $("password").removeAttribute("minlength");
      $("password").dataset.binding = "true";
      $("password").dispatchEvent(new Event("input"));
      $("password").placeholder = "已有邮箱账号请填原账号密码";
      $("password-help").textContent = "已有邮箱填写原密码。新密码至少 8 个字符，强度中或高。";
      $("submit").textContent = "绑定并完成";
      notice(capabilities.email_registration ? "请填写邮箱和验证码完成绑定，或选择暂不绑定。" : "邮箱验证码服务尚未开通，可以选择暂不绑定，继续 QQ 登录。");
      sync();
    } catch (error) { if (current === ticket) { cancel(); notice(error.message, true); } }
  }
  $("send-code").addEventListener("click", async () => {
    if (!$("email").reportValidity()) return;
    sending = true; sync();
    try { await api("/v1/auth/email-code", { email: $("email").value.trim(), purpose: binding ? "qq_bind" : "register", ticket: binding ? ticket : "" }); retryAt = Date.now() + 60000; notice("验证码已发送，请检查收件箱和垃圾邮件。10 分钟内有效。"); }
    catch (error) { notice(error.message, true); }
    finally { sending = false; sync(); }
  });
  form.addEventListener("submit", async event => {
    event.preventDefault(); if (busy || !form.reportValidity()) return;
    busy = true; sync();
    const wasBinding = binding;
    try {
      const data = await api(binding ? "/v1/auth/qq/bind" : "/v1/auth/register", { email: $("email").value.trim(), password: $("password").value, code: $("code").value, ...(binding ? { ticket } : {}) });
      $("password").value = ""; $("code").value = "";
      $("password").dispatchEvent(new Event("input"));
      if (wasBinding) complete(data); else notice("注册成功！请在 SnowRC 客户端使用邮箱和密码登录。");
    } catch (error) { notice(error.message, true); }
    finally { busy = false; sync(); }
  });
  $("qq").addEventListener("click", async () => {
    const popup = window.open("about:blank", "_blank");
    if (popup) popup.opener = null;
    busy = true; sync();
    try {
      const data = await api("/v1/auth/qq/start", { name: "SnowRC 官网授权" });
      const url = new URL(data.url);
      if (url.origin !== location.origin || url.pathname !== "/auth/qq/authorize" || !/^[a-f0-9]{64}$/i.test(data.ticket)) throw new Error("QQ 登录地址异常，请重试。");
      ticket = data.ticket; deadline = Date.now() + 590000;
      if (popup) popup.location.replace(url.href);
      else { cancel(); throw new Error("请允许本站打开 QQ 授权窗口，然后重试。"); }
      notice("请在新打开的 QQ 官方页面完成授权，再返回本页。"); timer = setTimeout(poll, 3000);
    } catch (error) { if (popup) popup.close(); notice(error.message, true); }
    finally { busy = false; sync(); }
  });
  $("skip").addEventListener("click", async () => {
    busy = true; sync();
    try { complete(await api("/v1/auth/qq/skip", { ticket })); } catch (error) { notice(error.message, true); }
    finally { busy = false; sync(); }
  });
  $("cancel-qq").addEventListener("click", () => { cancel(); notice("QQ 授权已取消，可以重新发起。"); });
  fetch("/v1/auth/config", { cache: "no-store", signal: AbortSignal.timeout(8000) }).then(response => { if (!response.ok) throw new Error(); return response.json(); }).then(data => {
    capabilities = { email_registration: data.email_registration === true, qq_login: data.qq_login === true };
    notice(capabilities.email_registration ? "使用真实邮箱获取验证码，再创建账号。" : "邮箱验证码服务暂未开通，当前无法创建邮箱账号。已有账号仍可在客户端登录，临时协助可免登录使用。"); sync();
  }).catch(() => { notice("暂时无法连接账号服务，请稍后重试。", true); sync(); });
  setInterval(sync, 1000);
})();
