document.addEventListener('DOMContentLoaded', () => {
  // Supply missing semantics in v1 pages without overriding custom labels.
  document.querySelector('div.header-row:not([role])')?.setAttribute('role', 'banner');
  document.querySelector('div.content-row:not([role])')?.setAttribute('role', 'main');
  document.querySelector('div.footer:not([role])')?.setAttribute('role', 'contentinfo');
  document.querySelector('img.logo:not([alt])')?.setAttribute('alt', 'EESSI');
  for (const cell of document.querySelectorAll('table.details th.main:empty')) {
    cell.textContent = cell.closest('#repositories') ? 'Repository' : 'Server';
  }
  for (const icon of document.querySelectorAll('td.geoapi span[aria-label]:not([role])')) {
    icon.setAttribute('role', 'img');
  }
  for (const list of document.querySelectorAll('#stratum0 ul.details > ul')) {
    if (!list.children.length && !list.textContent.trim()) list.remove();
  }

  // Without JavaScript the tables stay open. With it, use the browser's
  // disclosure keyboard handling and keep the table itself selectable.
  for (const box of document.querySelectorAll('.infobox[id$="_handler"]')) {
    const heading = box.querySelector(':scope > .infoblock');
    const content = box.querySelector(':scope > .expanded');
    if (!heading || !content) continue;
    const details = document.createElement('details');
    const summary = document.createElement('summary');
    summary.className = heading.className;
    summary.append(...heading.childNodes);
    details.append(summary, content);
    heading.replaceWith(details);
  }

  const holder = document.getElementById('history-bars');
  if (holder) renderHistory(holder);
});

function describeDay(day) {
  const status = day.s === 'NODATA' ? 'No data' : day.s;
  const serving = Number.isFinite(day.ok_fraction)
    ? ` · ${(day.ok_fraction * 100).toFixed(1)}% serving · ${day.transitions} transition${day.transitions === 1 ? '' : 's'}`
    : '';
  return `${day.d} · ${status}${serving}`;
}

function addTimeline(row, bars) {
  const strip = document.createElement('div');
  strip.className = 'history-strip';
  strip.setAttribute('role', 'group');
  strip.setAttribute('aria-label', `Daily status for ${row.dataset.server}, oldest first`);
  for (const day of bars) {
    const bar = document.createElement('span');
    bar.dataset.status = day.s;
    bar.title = describeDay(day);
    bar.setAttribute('aria-hidden', 'true');
    strip.append(bar);
  }

  const details = document.createElement('details');
  const summary = document.createElement('summary');
  const range = bars.length === 1 ? bars[0].d : `${bars[0].d} to ${bars[bars.length - 1].d}`;
  summary.textContent = `Daily results · ${range}`;
  summary.setAttribute('aria-label', `${summary.textContent} · ${row.dataset.server}`);
  details.append(summary);
  // Text equivalents are available without pointing at individual bars.
  details.addEventListener('toggle', () => {
    const days = document.createElement('ol');
    days.tabIndex = 0;
    for (const day of bars) {
      const item = document.createElement('li');
      item.textContent = describeDay(day);
      days.append(item);
    }
    details.append(days);
  }, { once: true });
  row.append(strip, details);
}

async function fetchHistory(holder) {
  const summary = holder.dataset.historySummaryUrl;
  if (summary) {
    try {
      const response = await fetch(summary);
      if (response.ok) {
        const data = await response.json();
        if (data.v === 1 && data.servers) return data;
      }
    } catch {
      // An older origin or an interrupted static export can lack the summary.
    }
  }
  const response = await fetch(holder.dataset.historyUrl || window.STATUS_HISTORY_URL || 'history.json');
  if (!response.ok) throw new Error();
  return response.json();
}

async function renderHistory(holder) {
  try {
    const { servers } = await fetchHistory(holder);
    const rows = document.createDocumentFragment();
    for (const name of Object.keys(servers).sort()) {
      const { uptime, bars } = servers[name];
      const row = document.createElement('div');
      row.className = 'history-server';
      row.dataset.server = name;
      const title = document.createElement('div');
      title.className = 'history-title';
      const host = document.createElement('strong');
      host.textContent = name;
      const summary = document.createElement('span');
      const count = uptime?.observed_samples_90d;
      summary.textContent = count
        ? `${(uptime.pct_90d * 100).toFixed(1)}% uptime · ${count} sample${count === 1 ? '' : 's'} in 90 days`
        : 'No observations in 90 days';
      title.append(host, summary);
      row.append(title);
      if (bars?.length) addTimeline(row, bars);
      rows.append(row);
    }
    holder.replaceChildren(rows.childElementCount ? rows : 'No history yet.');
    // Start long timelines at the newest day once every row is in the DOM.
    for (const strip of holder.querySelectorAll('.history-strip')) {
      if (strip.scrollWidth > strip.clientWidth) {
        strip.tabIndex = 0;
        strip.scrollLeft = strip.scrollWidth;
      }
    }
  } catch {
    holder.textContent = 'History unavailable.';
  }
}
