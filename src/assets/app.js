const $ = (s, root = document) => root.querySelector(s);
let toastTimer;
function toast(text) {
  $('#toast').textContent = text;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => $('#toast').textContent = '', 5000);
}

async function post(url, data = new FormData()) {
  // Doar torrentul pleacă întreg, ca fișier; restul sunt câmpuri simple, iar din fișierul VPN trimitem textul.
  if (url !== '/api/add') for (const [name, value] of [...data]) if (value instanceof File) {
    data.set('name', value.name);
    if (value.size > 64 << 10) throw new Error('Fișierul e prea mare. Alege fișierul .conf de la furnizor.');
    data.set(name, await value.text());
  }
  const body = url === '/api/add' ? data : new URLSearchParams(data);
  let response;
  try {
    response = await fetch(url, { method: 'POST', body, headers: { 'X-BoxTV': '1' } });
  } catch {
    throw new Error('BoxTV nu răspunde. Verifică rețeaua și încearcă din nou.');
  }
  const reply = await response.json().catch(() => ({}));
  if (!response.ok) throw new Error(reply.error || `Eroare ${response.status}`);
  return reply;
}

// Schimbă doar ce diferă, ca imaginile și barele să treacă lin dintr-o stare în alta.
function morph(old, next) {
  if (old.isEqualNode(next)) return;
  if (old.nodeType !== Node.ELEMENT_NODE) { old.data = next.data; return; }
  for (const { name } of [...old.attributes]) if (!next.hasAttribute(name) && !(name === 'open' && old.nodeName === 'DETAILS')) old.removeAttribute(name);
  for (const { name, value } of next.attributes) if (old.getAttribute(name) !== value) old.setAttribute(name, value);
  const key = node => node?.dataset?.key;
  [...next.childNodes].forEach((child, i) => {
    let here = old.childNodes[i];
    if (key(child) !== key(here)) {
      const moved = key(child) && [...old.childNodes].slice(i).find(n => key(n) === key(child));
      here = old.insertBefore(moved || child.cloneNode(true), here || null);
    }
    if (!here) old.append(child.cloneNode(true));
    else if (here.nodeName !== child.nodeName || (child.nodeName === 'IMG' && here.getAttribute('src') !== child.getAttribute('src'))) here.replaceWith(child.cloneNode(true));
    else morph(here, child);
  });
  while (old.childNodes.length > next.childNodes.length) old.lastChild.remove();
}

// Actualizeaza doar zonele data-live, ca formularele deschise sa nu fie pierdute.
let refreshing = false;
async function refresh() {
  if (refreshing || document.hidden || !$('[data-live=home],[data-live=files],[data-live=series],[data-live=setup],[data-live=tvs],[data-live=vpn]')) return;
  refreshing = true;
  try {
    const response = await fetch(location.href);
    // Dispozitivul nu mai e conectat.
    if (response.status === 401) { location.reload(); return; }
    if (!response.ok) return;
    // Titlul a fost șters sau redenumit.
    if (response.redirected) { location.href = response.url; return; }
    const fresh = new DOMParser().parseFromString(await response.text(), 'text/html');
    // Pregătirea s-a încheiat.
    if ($('[data-live=setup]') && !$('[data-live=setup]', fresh)) { location.href = '/'; return; }
    for (const area of document.querySelectorAll('[data-live]')) {
      const next = $(`[data-live=${area.dataset.live}]`, fresh);
      // Un meniu deschis nu trebuie să se închidă singur.
      if (!next || next.innerHTML === area.innerHTML || $('.menu[open]', area)) continue;
      morph(area, next);
    }
    // Setarile apar doar dupa ce torrentul are metadate.
    if ($('[data-change]', fresh) && !$('[data-change]')) location.reload();
  } catch { /* incercam din nou la urmatorul interval */ } finally { refreshing = false; }
}
setInterval(refresh, 3000);
document.addEventListener('visibilitychange', refresh);

function ask(dialog) {
  dialog.returnValue = '';
  dialog.showModal();
  return new Promise(done => dialog.addEventListener('close', () => done(dialog.returnValue === 'ok'), { once: true }));
}

document.addEventListener('click', event => {
  const inside = event.target.closest('.menu');
  const chosen = event.target.closest('.menu button');
  for (const menu of document.querySelectorAll('.menu[open]')) if (menu !== inside || chosen) menu.open = false;
});
document.addEventListener('keydown', event => {
  if (event.key !== 'Escape') return;
  const menu = $('.menu[open]');
  if (menu) { menu.open = false; $('summary', menu).focus(); }
});

document.addEventListener('click', async event => {
  const button = event.target.closest('[data-post],[data-edit]');
  if (!button) return;
  if (button.dataset.edit) return edit(button.dataset);
  const { post: url, confirm: title, text, ok } = button.dataset;
  if (title) {
    $('#confirm h2').textContent = title;
    $('#confirm .danger').textContent = ok;
    $('#confirm p').textContent = text;
    if (!await ask($('#confirm'))) return;
  }
  button.disabled = true;
  try {
    const reply = await post(url);
    if (reply.url) { location.href = reply.url; return; }
    toast(reply.message || '');
  } catch (e) { toast(e.message); }
  button.disabled = false;
  refresh();
});

function edit(data) {
  const dialog = $('#edit'), form = $('form', dialog), error = $('.error', dialog);
  const only = data.only === 'title';
  for (const input of form.elements) if (input.name) {
    input.value = data[input.name] ?? '';
    if (input.name !== 'title') input.closest('label').hidden = only;
  }
  const toggle = () => $('.serial', form).hidden = only || form.kind.value !== 'serial';
  form.kind.onchange = toggle;
  toggle();
  error.textContent = '';
  form.onsubmit = async event => {
    if (event.submitter?.value !== 'ok') return;
    event.preventDefault();
    event.submitter.disabled = true;
    try {
      await post(data.edit, new FormData(form));
      dialog.close();
      refresh();
    } catch (e) { error.textContent = e.message; }
    event.submitter.disabled = false;
  };
  dialog.showModal();
}

document.addEventListener('change', async event => {
  const select = event.target.closest('[data-change]');
  if (!select) return;
  const box = select.type === 'checkbox', data = new FormData();
  data.set('value', box ? +select.checked : select.value);
  try { toast((await post(select.dataset.change, data)).message || 'Salvat'); } catch (e) {
    toast(e.message);
    if (box) select.checked = !select.checked;
  }
  refresh();
});

// Comenzile gata scrise din pagina unui televizor.
document.addEventListener('click', event => {
  const button = event.target.closest('[data-fill]');
  if (button) button.closest('form').elements[button.dataset.fill].value = button.dataset.text;
});

for (const settings of document.querySelectorAll('[data-save]')) settings.addEventListener('submit', async event => {
  event.preventDefault();
  const button = $('button:not([type])', settings), error = $('.error', settings), label = button.textContent;
  error.textContent = '';
  button.disabled = true;
  button.textContent = button.dataset.busy || label;
  try {
    const reply = await post(settings.dataset.save, new FormData(settings));
    if (reply.reload) { location.reload(); return; }
    if (reply.url) { location.href = reply.url; return; }
    settings.reset();
    toast(reply.message || 'Salvat');
  } catch (e) { error.textContent = e.message; }
  button.disabled = false;
  button.textContent = label;
});

// Lista subtitrărilor: la trecerea cu mouse-ul, la focus sau la atingere.
const tip = $('#tip');
let tipOwner, tipTimer;
function showTip(button) {
  clearTimeout(tipTimer);
  if (tipOwner === button && !tip.hidden) return;
  tipOwner = button;
  tip.replaceChildren(button.nextElementSibling.content.cloneNode(true));
  $('ul', tip).classList.toggle('many', $('ul', tip).children.length > 8);
  tip.hidden = false;
  tip.scrollTop = 0;
  const at = button.getBoundingClientRect(), { width, height } = tip.getBoundingClientRect();
  const above = at.top - height - 8;
  tip.style.left = `${Math.max(12, Math.min(at.right - width, innerWidth - width - 12))}px`;
  tip.style.top = `${above >= 8 ? above : Math.max(8, Math.min(at.bottom + 8, innerHeight - height - 8))}px`;
}
function hideTip() { clearTimeout(tipTimer); tip.hidden = true; tipOwner = null; }
document.addEventListener('pointerover', event => {
  if (event.pointerType !== 'mouse') return;
  const button = event.target.closest('.subs');
  if (button) showTip(button);
  else if (event.target.closest('#tip')) clearTimeout(tipTimer);
  else if (!tip.hidden) { clearTimeout(tipTimer); tipTimer = setTimeout(hideTip, 150); }
});
document.addEventListener('focusin', event => event.target.matches('.subs:focus-visible') ? showTip(event.target) : hideTip());
document.addEventListener('click', event => {
  const button = event.target.closest('.subs');
  if (button) showTip(button); else if (!event.target.closest('#tip')) hideTip();
});
document.addEventListener('keydown', event => { if (event.key === 'Escape') hideTip(); });
addEventListener('scroll', hideTip, { passive: true });

// Televizoarele din rețea: panoul din dreapta jos și lista de la „Redă”.
const ICONS = { play: 'M8 5.500v13l11-6.500z', pause: 'M8.500 5.500v13M15.500 5.500v13', stop: 'M7 7h10v10H7z', tv: 'M4 5.500h16v11H4zM9 20h6', browser: 'M4 5h16v14H4zM4 9h16', search: 'M19 12a7 7 0 1 1-2.100-5M19 4v4h-4' };
function icon(name) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg'), path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
  svg.setAttribute('viewBox', '0 0 24 24');
  path.setAttribute('d', ICONS[name]);
  svg.append(path);
  svg.classList.add(name);
  return svg;
}
function make(tag, props = {}, ...children) {
  const node = Object.assign(document.createElement(tag), props);
  node.append(...children);
  return node;
}
const panel = $('#players'), choose = $('#choose');
let players = [], chosen = null, searching = false;
const clock = s => `${s >= 3600 ? `${Math.floor(s / 3600)}:` : ''}${String(Math.floor(s / 60) % 60).padStart(s >= 3600 ? 2 : 1, '0')}:${String(s % 60).padStart(2, '0')}`;

async function command(player, action, button) {
  button.disabled = true;
  try { await post(`/api/players/${encodeURIComponent(player.id)}/${action}`); } catch (e) { toast(e.message); }
  await loadPlayers();
}

function playerRow(p) {
  const text = { play: 'Redă', pause: 'Pauză', busy: 'Se încarcă', menu: 'Pornit din meniul televizorului' }[p.state] || 'Pornit';
  const time = p.duration ? ` · ${clock(p.position)} din ${clock(p.duration)}` : '';
  const info = make('div', {}, make('strong', { textContent: p.name }));
  if (p.title && p.state) info.append(make('p', { textContent: p.title }));
  info.append(make('small', { textContent: text + time }));
  const row = make('li', { className: p.state || 'idle' }, icon('tv'), info);
  const button = (action, label) => {
    const b = make('button', { type: 'button', title: label, ariaLabel: `${label} pe ${p.name}`, onclick: () => command(p, action, b) }, icon(action));
    return b;
  };
  if (p.state === 'play' || p.state === 'busy') row.append(button('pause', 'Pauză'), button('stop', 'Stop'));
  if (p.state === 'pause') row.append(button('play', 'Continuă'), button('stop', 'Stop'));
  return row;
}

let shown = '';
function drawPlayers() {
  const now = JSON.stringify([players, searching]);
  if (now === shown) return;
  shown = now;
  if (panel) {
    const online = players.filter(p => p.online);
    panel.hidden = !online.length;
    panel.classList.toggle('active', online.some(p => p.state));
    // Reconstruim panoul fără să pierdem butonul pe care e focusul.
    const focused = panel.contains(document.activeElement) && document.activeElement.getAttribute('aria-label');
    panel.replaceChildren(make('ul', {}, ...online.map(playerRow)));
    if (focused) [...panel.querySelectorAll('button')].find(b => b.getAttribute('aria-label') === focused)?.focus();
  }
  if (!choose.hidden) drawChoice();
}

async function loadPlayers() {
  if (document.hidden) return;
  try {
    const response = await fetch('/api/players');
    if (response.ok) { players = await response.json(); drawPlayers(); }
  } catch { /* încercăm din nou la următorul interval */ }
}

function drawChoice() {
  const { play: id, only } = chosen.dataset;
  const list = make('ul');
  for (const p of players) {
    const note = !p.online ? 'Stins sau deconectat' : p.state ? `Acum: ${p.title || 'altceva'}` : '';
    const button = make('button', { type: 'button', disabled: !p.online }, icon('tv'), make('span', { textContent: p.name }, ...note ? [make('small', { textContent: note })] : []));
    button.onclick = async () => {
      closeChoice();
      toast(`Pornesc pe ${p.name}…`);
      const data = new FormData();
      data.set('media', id);
      try { toast((await post(`/api/players/${encodeURIComponent(p.id)}/play`, data)).message); } catch (e) { toast(e.message); }
      loadPlayers();
    };
    list.append(make('li', {}, button));
  }
  if (!players.length) list.append(make('li', { className: 'soft', textContent: searching ? 'Caut televizoare…' : 'Niciun televizor găsit. Verifică dacă e pornit și în aceeași rețea.' }));
  if (!only) list.append(make('li', { className: 'browser' }, make('a', { href: `/reda/${id}` }, icon('browser'), make('span', { textContent: 'În browser' }))));
  const again = make('button', { type: 'button', title: 'Caută din nou', ariaLabel: 'Caută din nou', disabled: searching, onclick: searchPlayers }, icon('search'));
  again.classList.toggle('searching', searching);
  choose.replaceChildren(make('div', { className: 'head' }, make('h3', { textContent: 'Redă pe' }), again), list);
  const at = chosen.getBoundingClientRect(), { width, height } = choose.getBoundingClientRect();
  choose.style.left = `${Math.max(12, Math.min(at.left + at.width / 2 - width / 2, innerWidth - width - 12))}px`;
  choose.style.top = `${Math.max(8, Math.min(at.bottom + 8, innerHeight - height - 8))}px`;
}

async function searchPlayers() {
  searching = true;
  drawPlayers();
  try { players = await (await post('/api/players/search')); } catch (e) { toast(e.message); }
  searching = false;
  drawPlayers();
}

function closeChoice() { choose.hidden = true; chosen = null; }
if (choose) {
  document.addEventListener('click', event => {
    const button = event.target.closest('[data-play]');
    if (button) {
      if (chosen === button) return closeChoice();
      chosen = button;
      choose.hidden = false;
      drawChoice();
      $('button:enabled, a', choose)?.focus({ preventScroll: true });
      if (!players.length) searchPlayers(); else loadPlayers();
    } else if (!choose.hidden && !event.composedPath().includes(choose)) closeChoice();
  });
  document.addEventListener('keydown', event => {
    if (event.key === 'Escape' && !choose.hidden) { const back = chosen; closeChoice(); back.focus(); }
  });
  addEventListener('scroll', () => choose.hidden || closeChoice(), { passive: true });
  loadPlayers();
  setInterval(loadPlayers, 3000);
  document.addEventListener('visibilitychange', loadPlayers);
}

// Playerul din browser.
const video = $('.player video');
if (video) {
  const cannot = $('.cannot'), load = () => { cannot.hidden = true; video.controls = true; video.src = video.dataset.src; };
  const refuse = () => { cannot.hidden = false; video.controls = false; video.pause(); };
  // Fără verificare, unele browsere redau doar sunetul sau arată culori greșite.
  if (video.dataset.kind && video.canPlayType(video.dataset.kind)) load(); else refuse();
  $('#anyway').onclick = load;
  video.addEventListener('error', () => video.error?.code !== 2 && refuse());
  video.addEventListener('loadedmetadata', () => video.videoWidth || refuse());
  video.addEventListener('ended', () => { if (video.dataset.next) location.href = video.dataset.next; });
  // Bara de sus dispare odată cu comenzile playerului.
  let hide;
  const wake = () => {
    document.body.classList.remove('quiet');
    clearTimeout(hide);
    hide = setTimeout(() => document.body.classList.toggle('quiet', !video.paused), 3000);
  };
  for (const name of ['pointermove', 'pointerdown', 'keydown']) addEventListener(name, wake);
  for (const name of ['play', 'pause']) video.addEventListener(name, wake);
  wake();
}

const add = $('#add');
if (add) {
  const error = $('.error', add);
  add.addEventListener('submit', async event => {
    event.preventDefault();
    const button = $('button', add);
    error.textContent = '';
    button.disabled = true;
    button.textContent = 'Se trimite…';
    try {
      const reply = await post('/api/add', new FormData(add));
      if (reply.duplicate) {
        error.textContent = 'Există deja în Transmission: ';
        const link = document.createElement('a');
        link.href = reply.url;
        link.textContent = reply.name;
        error.append(link);
      } else location.href = reply.url;
    } catch (e) { error.textContent = e.message; }
    button.disabled = false;
    button.textContent = 'Adaugă';
  });
  let depth = 0;
  const over = on => document.body.classList.toggle('dragging', on);
  addEventListener('dragenter', () => { depth++; over(true); });
  addEventListener('dragleave', () => { if (--depth <= 0) { depth = 0; over(false); } });
  addEventListener('dragover', event => event.preventDefault());
  addEventListener('drop', event => {
    event.preventDefault();
    depth = 0; over(false);
    const text = event.dataTransfer.getData('text/plain');
    if (event.dataTransfer.files.length) add.file.files = event.dataTransfer.files;
    else if (/^magnet:/i.test(text)) add.magnet.value = text;
  });
}

const setup = $('#setup');
if (setup) setup.addEventListener('submit', async event => {
  event.preventDefault();
  const button = $('button', setup), error = $('.error', setup);
  error.textContent = '';
  button.disabled = true;
  try {
    await post('/api/setup', new FormData(setup));
    location.reload();
  } catch (e) { error.textContent = e.message; }
  button.disabled = false;
});
