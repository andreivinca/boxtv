const $ = (s, root = document) => root.querySelector(s);
let toastTimer;
function toast(text) {
  $('#toast').textContent = text;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => $('#toast').textContent = '', 5000);
}

async function post(url, data = new FormData()) {
  // Doar adăugarea trimite un fișier; restul sunt câmpuri simple.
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
  if (refreshing || document.hidden || !$('[data-live=home],[data-live=files],[data-live=series],[data-live=setup],[data-live=tvs]')) return;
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

document.addEventListener('click', async event => {
  const button = event.target.closest('[data-copy]');
  if (!button) return;
  const code = button.parentElement.querySelector('code');
  getSelection().selectAllChildren(code);
  // Fără HTTPS, navigator.clipboard lipsește.
  const done = await navigator.clipboard?.writeText(code.textContent).then(() => true, () => false) || document.execCommand('copy');
  toast(done ? 'Comanda a fost copiată' : 'Comanda e selectată. Copiaz-o cu Ctrl+C.');
});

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
