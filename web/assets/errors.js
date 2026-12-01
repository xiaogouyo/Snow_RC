'use strict';
(() => {
  const form = document.querySelector('#error-search');
  const query = document.querySelector('#query');
  const cards = [...document.querySelectorAll('.error-card')];
  const count = document.querySelector('#error-count');
  const empty = document.querySelector('#no-errors');
  function filter() {
    const terms = query.value.trim().toLocaleLowerCase().split(/\s+/).filter(Boolean);
    let matches = 0;
    for (const card of cards) {
      const text = card.textContent.toLocaleLowerCase();
      card.hidden = !terms.every(term => text.includes(term));
      if (!card.hidden) matches++;
    }
    count.textContent = matches === cards.length ? `共 ${matches} 个错误码` : `找到 ${matches} 个错误码`;
    empty.hidden = matches > 0;
  }
  function locate() {
    const code = location.hash.slice(1).toUpperCase();
    if (!/^[A-Z]+-\d{3}$/.test(code)) return;
    const card = document.getElementById(code);
    if (card) {
      query.value = code;
      filter();
      card.scrollIntoView();
    }
  }
  query.addEventListener('input', filter);
  form.addEventListener('submit', event => event.preventDefault());
  form.addEventListener('reset', () => { query.value = ''; filter(); history.replaceState(null, '', location.pathname); query.focus(); });
  window.addEventListener('hashchange', locate);
  locate();
})();
