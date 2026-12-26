// Rulează în lumea izolată a aplicației; pagina nu o vede și nu are cod propriu.
(() => {
  'use strict';
  const d = document, r = d.documentElement, end = d.createElement('rm-end');
  const post = (...m) => window.webkit.messageHandlers.mail.postMessage([ID, ...m].join(' '));
  const px = v => parseFloat(v) || 0;
  let level = ASKED, told = '', asked = false, reached = false, anchor = null, at = 0, kept = 0, held = 0;
  d.body.append(end);
  const measure = () => {
    asked = false;
    // Vederea s-a lățit fără să se schimbe mărimea: prima măsurătoare venise înaintea locului ei adevărat.
    if (kept && innerWidth > kept + 1 && devicePixelRatio === held) { kept = 0; r.style.removeProperty('width'); }
    const s = getComputedStyle(d.body), page = d.scrollingElement || r;
    let h = end.getBoundingClientRect().bottom + scrollY + px(s.paddingBottom) + px(s.borderBottomWidth) + px(s.marginBottom);
    // Elementele așezate în afara fluxului se văd doar în înălțimea derulabilă.
    if (page.scrollHeight > innerHeight + 1 && page.scrollHeight > h + 1) { h = page.scrollHeight; reached = true; }
    else if (reached && h < innerHeight && page.scrollHeight >= innerHeight - 1) h = innerHeight;
    const need = Math.max(page.scrollWidth, r.scrollWidth), over = need > innerWidth + 1 && need <= innerWidth * 1.15;
    const now = [need, innerWidth, Math.ceil(h * 100) / 100, devicePixelRatio / level].join(' ');
    // Întâi locul citit, ca aplicația să țină pe ecran imaginea veche până se mută și derularea.
    if (anchor?.isConnected) {
      const y = anchor.getBoundingClientRect().top + scrollY;
      if (!(Math.abs(y - at) < 0.5)) post('moved', at = y);
    }
    if (now !== told) post('size', told = now);
    // Un tabel de 100% cu margini iese mereu cu câțiva pixeli, oricât loc ar primi. Așezarea rămâne cea
    // de la lățimea asta și doar se micșorează, altfel ar ajunge la varianta pentru ecrane late.
    if (over && !kept) { kept = innerWidth; held = devicePixelRatio; r.style.setProperty('width', kept + 'px', 'important'); }
    // Micșorată, a ajuns totuși la varianta lată: aceea se așază liber.
    else if (kept && innerWidth > kept + 1 && need > innerWidth + 1) r.style.removeProperty('width');
  };
  const soon = () => { if (!asked) { asked = true; requestAnimationFrame(measure); } };
  // Desenul pleacă spre aplicație chiar după cadru, înaintea oricărui cronometru: mesajul nostru ajunge după el.
  const drawn = then => requestAnimationFrame(() => setTimeout(then));
  const seen = new ResizeObserver(soon);
  seen.observe(d.body); seen.observe(r);
  for (const e of ['load', 'error', 'toggle', 'change']) d.addEventListener(e, soon, true);
  // În locul semnului de imagine lipsă: o suprafață liniștită, sau textul imaginii dacă nu are mărime.
  const EMPTY = 'data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7';
  const missing = i => {
    if (i.tagName !== 'IMG' || i.src === EMPTY) return;
    const w = i.offsetWidth, alt = i.alt.trim();
    let h = i.offsetHeight;
    // Fără înălțime scrisă, semnul de imagine lipsă o face pătrată: o fâșie ajunge.
    if (w > 160 && Math.abs(w - h) < 2 && !i.getAttribute('height') && !i.style.height) h = Math.round(w / 4);
    if (w > 24 && h > 24) {
      i.style.cssText += `;width:${w}px;height:${h}px;background:rgba(127,127,127,.14);border-radius:6px`;
      // Sfatul îl așază aplicația, deci rămâne scurt.
      i.title = alt.replace(/\s+/g, ' ').slice(0, 300);
    } else {
      if (alt) i.after(alt);
      i.style.display = 'none';
    }
    i.removeAttribute('srcset');
    i.closest('picture')?.querySelectorAll('source').forEach(s => s.remove());
    i.src = EMPTY;
  };
  d.addEventListener('error', e => missing(e.target), true);
  for (const i of d.images) if (i.complete && !i.naturalWidth) missing(i);
  addEventListener('resize', () => { told = ''; at = NaN; soon(); });
  d.fonts.ready.then(soon);
  d.addEventListener('focusin', e => {
    if (e.target.matches(':focus-visible')) { const b = e.target.getBoundingClientRect(); post('focus', b.top + scrollY, b.height); }
  });
  // Spune când mărimea sau locul cerut chiar se văd.
  window.rmShown = (n, h) => {
    let tries = 0;
    const wait = () => Math.abs(innerHeight - h) > 2 && tries++ < 60 ? requestAnimationFrame(wait) : drawn(() => post('ack', n));
    wait();
  };
  window.rmGo = (n, y) => { scrollTo({ top: y, behavior: 'instant' }); drawn(() => post('ack', n)); };
  // Lățimea s-a schimbat dus-întors înainte să afle pagina: fără altă măsurătoare, un mesaj lat ar rămâne tăiat.
  window.rmSize = () => { told = ''; soon(); };
  // Mărimea cerută paginii, primită odată cu ea: ce e în plus a adăugat WebKit.
  window.rmZoom = v => { level = v; told = ''; soon(); };
  window.rmFree = () => { kept = 0; r.style.removeProperty('width'); told = ''; soon(); };
  // Ce se citește acum: când se schimbă ceva mai sus, locul acesta rămâne pe loc.
  // Răspunsul e în pixeli de ecran: până ajunge, aplicația a putut trece la altă mărime.
  window.rmRead = (y, wide, zoom) => {
    // Pagina nu s-a măsurat încă la lățimea pentru care s-a socotit locul: rămâne cel știut.
    if (Math.abs(innerWidth - wide / zoom) > 2 || !told.includes(` ${innerWidth} `)) return;
    anchor = null;
    let top = -1;
    for (let i = 4; y > 0 && i < 260; i += 32) {
      const e = d.elementFromPoint(innerWidth / 2, y - scrollY + i);
      if (!e || e === d.body || e === r) continue;
      const t = e.getBoundingClientRect().top + scrollY;
      if (t > top) { top = t; anchor = e; }
    }
    if (anchor) post('read', (at = top) * zoom);
  };
  window.rmPlace = name => {
    const to = d.getElementById(name) || d.getElementsByName(name)[0];
    if (to) post('place', to.getBoundingClientRect().top + scrollY);
  };
  measure();
})();
