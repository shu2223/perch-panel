(() => {
  const el = id => document.getElementById(id);
  const form = el('enroll'), inputs = form.elements, demo = form.dataset.demo === 'true';
  const pwd = el('pwd').querySelector('input'), key = el('key').querySelector('textarea');
  const start = el('start'), box = el('copy-box'), output = el('progress');
  const choice = el('host-key');
  let manual = false, scanned = null, job = '', busy = false, attempts = 0;
  function say(text, warn = false) {
    output.textContent = text;
    output.classList.toggle('warn', warn);
  }
  function lock(value) {
    busy = value;
    start.disabled = value || demo;
    el('auto').disabled = el('manual').disabled = value;
    for (const control of form.querySelectorAll('input,textarea,select')) {
      control.disabled = value || demo || (manual && el('ssh').contains(control));
    }
    const privateKey = inputs.auth.value === 'key';
    el('pwd').hidden = privateKey;
    el('key').hidden = !privateKey;
    pwd.disabled ||= privateKey;
    key.disabled ||= !privateKey;
    pwd.required = !!scanned && !privateKey;
    key.required = !!scanned && privateKey;
  }
  function reset() {
    scanned = null;
    choice.replaceChildren();
    el('verify').hidden = true;
    start.textContent = manual ? '生成安装命令' : '读取 SSH 指纹';
    lock(false);
  }
  function mode(value) {
    if (busy) return;
    clearTimeout(timer);
    ++revision;
    manual = value;
    el('automatic-route').hidden = manual;
    el('ssh').hidden = manual;
    inputs.name.required = manual;
    inputs.name.placeholder = manual ? '例如 东京应用服务器' : '选填，默认使用 IP 地址';
    for (const id of ['manual','auto']) {
      const selected = (id === 'manual') === manual;
      el(id).className = selected ? 'primary' : 'control';
      el(id).setAttribute('aria-pressed', String(selected));
    }
    pwd.value = key.value = '';
    say('');
    reset();
  }
  el('manual').onclick = () => mode(true);
  el('auto').onclick = () => mode(false);
  function showKey() {
    const type = choice.selectedOptions[0].dataset.type;
    el('fingerprint').textContent = choice.value;
    el('key-check').textContent = 'ssh-keygen -E sha256 -lf /etc/ssh/ssh_host_' + type + '_key.pub';
  }
  let timer, revision = 0;
  function scheduleScan() {
    clearTimeout(timer);
    const ticket = ++revision;
    if (demo || manual || busy) return;
    const host = inputs.host.value.trim(), port = inputs.port.value;
    if (!host || !port || !inputs.port.validity.valid) return;
    start.disabled = true;
    start.textContent = '正在读取 SSH 指纹…';
    timer = setTimeout(async () => {
      const current = () => ticket === revision && !manual &&
        inputs.host.value.trim() === host && inputs.port.value === port;
      try {
        const r = await send({op:'scan',host,port});
        if (!current()) return;
        if (!r.keys?.length) throw Error('没有可核对的 SSH 主机密钥，请刷新页面后重新读取');
        choice.replaceChildren();
        for (const k of r.keys) {
          const rsa = k.algorithm === 'ssh-rsa';
          const label = rsa ? 'RSA（仅 SHA-2 签名）' : k.algorithm;
          const option = new Option(label + ' · ' + k.bits + ' 位', k.fingerprint);
          option.dataset.type = rsa ? 'rsa' : k.algorithm === 'ssh-ed25519' ? 'ed25519' : 'ecdsa';
          choice.add(option);
        }
        scanned = {host, port};
        showKey();
        el('verify').hidden = false;
        start.textContent = '指纹一致，确认安装';
        say('');
        lock(false);
      } catch (err) {
        if (!current()) return;
        reset();
        say(err.message, true);
      }
    }, 500);
  }
  form.oninput = e => {
    if (e.target === choice) return showKey();
    if (busy || manual) return;
    if ([inputs.host,inputs.port,inputs.user,inputs.auth].includes(e.target)) pwd.value = key.value = '';
    if ([inputs.host,inputs.port].includes(e.target)) {
      say('');
      reset();
      scheduleScan();
    } else if (e.target === inputs.auth) {
      const scanning = start.disabled;
      lock(false);
      start.disabled = scanning;
    }
  };
  mode(false);
  async function send(data) {
    const response = await fetch('/fleet/add', {method:'POST',body:new URLSearchParams(data)});
    if (!response.ok || response.redirected) throw Error('请检查登录状态和管理中心权限。');
    const result = await response.json();
    if (result.error) throw Error(result.error);
    return result;
  }
  function clearCommand() {
    box.hidden = true;
    el('command').value = '';
    el('copy').textContent = '复制命令';
  }
  async function check(id) {
    if (id !== job) return;
    try {
      const r = await send({op:'status', job:id});
      if (id !== job) return;
      if (r.state !== 'waiting') clearCommand();
      el('cancel').hidden = !manual || !['waiting', 'installing'].includes(r.state);
      if (r.state === 'connecting') say('正在验证 SSH 登录、检查系统和直连中心…');
      if (r.state === 'tunneling') say('直连失败，正在建立私密隧道并核对中心 TLS 证书…');
      if (r.state === 'failed') {
        job = '';
        say(r.message + (r.paired ? '。已登记主机，请检查远端服务和服务器列表，勿重复安装。' : '。请核对后重试。'), true);
        el('result').hidden = !r.paired;
        if (!r.paired) reset();
        return;
      }
      if (r.state === 'ready') {
        say(r.name + ' 已上线，已读取 ' + r.hostname + ' 的系统信息。');
        el('result').hidden = false;
        job = '';
        return;
      }
      if (r.state === 'expired') {
        say('授权已失效。请先核对原服务，再重新安装。', true);
        job = '';
        reset();
        return;
      }
      if (r.state === 'waiting') say('等待新主机执行命令 · 剩余 ' + r.seconds + ' 秒');
      if (r.state === 'installing') say(manual ? '新主机已领取安装包信息，等待 Agent 连接。若终端报错，请检查服务和网络。' : '正在传输安装包、启动服务并检查采样…');
      if (r.state === 'sampling') {
        say(r.online ? '已连接，等待系统采样…' : '已配对，等待主机上线…');
        el('result').hidden = false;
      }
    } catch {
      say('暂时无法查询，请检查连接或返回服务器列表复查。', true);
    }
    if (++attempts < 330) setTimeout(() => check(id), 2000);
    else {
      say('等待超时，请先返回服务器列表检查连接和服务状态，再决定是否重试。', true);
      job = '';
      clearCommand();
      el('cancel').hidden = true;
      el('result').hidden = false;
      reset();
    }
  }
  el('cancel').onclick = async () => {
    try {
      const r = await send({op:'cancel',job});
      if (r.state !== 'expired') return check(job);
      job = '';
      clearCommand();
      el('cancel').hidden = true;
      say('授权已作废。此操作不会卸载已启动的服务。');
      reset();
    } catch (e) { say(e.message,true); }
  };
  el('copy').onclick = async () => {
    try {
      await navigator.clipboard.writeText(el('command').value);
      el('copy').textContent = '已复制';
    } catch {
      el('command').select();
      el('copy').textContent = '已选中，请手动复制';
    }
  };
  form.onsubmit = async e => {
    e.preventDefault();
    if (busy || demo) return;
    const data = Object.fromEntries(new FormData(form));
    lock(true);
    try {
      if (!manual && (!scanned || scanned.host !== data.host.trim() || scanned.port !== data.port)) {
        lock(false);
        reset();
        scheduleScan();
        return;
      }
      if (!manual) data.host = scanned.host;
      say(manual ? '正在生成命令…' : '正在连接新主机、安装服务并验证，等待期间请保留此页…');
      el('verify').hidden = true;
      data.op = manual ? 'command' : 'install';
      if (!manual) {
        data.secret = data.auth === 'key' ? key.value : pwd.value;
        data.fingerprint = el('fingerprint').textContent;
      }
      pwd.value = key.value = '';
      const r = await send(data);
      job = r.job;
      if (manual) {
        el('command').value = r.command;
        box.hidden = false;
      }
      attempts = 0;
      check(job);
    } catch (err) {
      say(err.message + '。请核对后重试。', true);
      reset();
    }
  };
})();
