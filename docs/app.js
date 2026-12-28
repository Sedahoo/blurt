// blurt landing page: a simulated version of the real thing.
(() => {
  const $ = (s, r = document) => r.querySelector(s);
  const $$ = (s, r = document) => [...r.querySelectorAll(s)];
  const reduce = matchMedia('(prefers-reduced-motion: reduce)').matches;

  const typed = $('[data-typed]'), mirror = $('[data-mirror]'), history = $('[data-history]');
  const hint = $('[data-hint]'), phone = $('[data-phone]'), label = $('[data-ptt-label]');
  const keycap = $('[data-keycap]'), pttButtons = $$('[data-ptt]');

  const phrases = [
    'add a dark mode toggle to the settings page',
    'and write a test that covers it',
    'then run the test suite and fix anything that breaks',
  ];
  let phraseIndex = 0, held = false, timer = null, words = [], text = '';

  const render = () => {
    typed.textContent = text;
    mirror.textContent = text || '(empty prompt)';
    mirror.classList.toggle('empty', !text);
    // Follow the newest words, like the real app.
    for (const el of [mirror, typed.parentElement]) {
      el.scrollTop = el.scrollHeight;
      el.classList.toggle('clipped', el.scrollHeight > el.clientHeight + 1);
    }
  };

  function press() {
    if (held) return;
    held = true;
    pttButtons.forEach(b => { b.classList.add('on'); b.setAttribute('aria-pressed', 'true'); });
    phone.classList.add('on'); keycap.classList.add('down');
    label.textContent = 'listening';
    hint.textContent = '● recording'; hint.classList.add('rec');
    navigator.vibrate?.(12);
    words = phrases[phraseIndex % phrases.length].split(' ');
    phraseIndex++;
    const base = text ? text + ' ' : '';
    let i = 0;
    const step = () => {
      if (!held || i >= words.length) return;
      i++;
      text = base + words.slice(0, i).join(' ');
      render();
      timer = setTimeout(step, 150 + Math.random() * 90);
    };
    if (reduce) { text = base + words.join(' '); render(); }
    else timer = setTimeout(step, 260);
  }

  function release() {
    if (!held) return;
    held = false; clearTimeout(timer);
    pttButtons.forEach(b => { b.classList.remove('on'); b.setAttribute('aria-pressed', 'false'); });
    phone.classList.remove('on'); keycap.classList.remove('down');
    label.textContent = 'hold to talk';
    hint.textContent = text ? 'tap enter to send' : 'hold space to speak'; hint.classList.remove('rec');
  }

  function enter() {
    const btn = $('[data-enter]');
    btn.classList.add('tap'); setTimeout(() => btn.classList.remove('tap'), 140);
    if (!text) return;
    const you = document.createElement('p'); you.className = 'you'; you.textContent = text;
    history.querySelector('.dim')?.remove();
    history.append(you);
    while (history.children.length > 3) history.firstElementChild.remove();
    text = ''; render(); hint.textContent = 'hold space to speak';
    setTimeout(() => {
      const r = document.createElement('p'); r.className = 'reply'; r.textContent = '● Claude Code picks it up from here.';
      history.append(r);
      while (history.children.length > 3) history.firstElementChild.remove();
    }, reduce ? 0 : 500);
  }

  pttButtons.forEach(b => {
    b.setAttribute('aria-pressed', 'false');
    b.addEventListener('pointerdown', e => { e.preventDefault(); b.setPointerCapture?.(e.pointerId); press(); });
    ['pointerup', 'pointercancel', 'lostpointercapture'].forEach(ev => b.addEventListener(ev, release));
    b.addEventListener('keydown', e => { if ((e.key === ' ' || e.key === 'Enter') && !e.repeat) { e.preventDefault(); e.stopPropagation(); press(); } });
    b.addEventListener('keyup', e => { if (e.key === ' ' || e.key === 'Enter') { e.preventDefault(); e.stopPropagation(); release(); } });
    b.addEventListener('contextmenu', e => e.preventDefault());
  });
  $('[data-enter]').addEventListener('click', enter);

  // The real Space and Enter keys drive the demo while it's on screen.
  let demoVisible = true;
  new IntersectionObserver(([e]) => { demoVisible = e.isIntersecting; if (!demoVisible) release(); }, { threshold: .35 })
    .observe($('.hero-demo'));
  const interactive = el => el && el.closest('a, button, summary, input, textarea, select, [contenteditable]');
  document.addEventListener('keydown', e => {
    if (!demoVisible || e.metaKey || e.ctrlKey || e.altKey || interactive(document.activeElement)) return;
    if (e.key === ' ') { e.preventDefault(); if (!e.repeat) press(); }
    else if (e.key === 'Enter' && !e.repeat) { e.preventDefault(); enter(); }
  });
  document.addEventListener('keyup', e => { if (e.key === ' ' && held) { e.preventDefault(); release(); } });
  window.addEventListener('blur', release);

  // Sticky "how it works" phone follows the steps.
  const howPhone = $('[data-how-phone]'), howMirror = $('[data-how-mirror]'), howLabel = $('[data-how-label]');
  const sample = 'add a dark mode toggle to the settings page';
  const steps = $$('.steps li');
  const setStep = n => {
    steps.forEach(s => s.classList.toggle('active', +s.dataset.step === n));
    howPhone.dataset.state = n;
    howLabel.textContent = n === 2 ? 'listening' : 'hold to talk';
    howMirror.textContent = n === 3 ? sample : '(empty prompt)';
    howMirror.classList.toggle('empty', n !== 3);
  };
  const stepObserver = new IntersectionObserver(entries => {
    entries.forEach(e => { if (e.isIntersecting) setStep(+e.target.dataset.step); });
  }, { rootMargin: '-45% 0px -45% 0px' });
  steps.forEach(s => stepObserver.observe(s));
  setStep(0);

  // Copy buttons.
  $$('[data-copy]').forEach(btn => btn.addEventListener('click', async () => {
    const code = btn.parentElement.querySelector('code').innerText
      .split('\n').filter(l => !l.trim().startsWith('#')).join('\n').trim();
    try { await navigator.clipboard.writeText(code); btn.textContent = 'copied'; btn.classList.add('done'); }
    catch { btn.textContent = 'select it'; }
    setTimeout(() => { btn.textContent = 'copy'; btn.classList.remove('done'); }, 1600);
  }));

  // Reveal headings and blocks as they scroll in.
  if (!reduce) {
    const targets = $$('main section:not(.hero) h2, .lanes, .keycap, .needs-list, .cmds, .faq, .local p, .outro .ts-button');
    const io = new IntersectionObserver(es => es.forEach(e => { if (e.isIntersecting) { e.target.classList.add('in'); io.unobserve(e.target); } }), { threshold: .15 });
    targets.forEach(t => { t.setAttribute('data-reveal', ''); io.observe(t); });
  }
})();
