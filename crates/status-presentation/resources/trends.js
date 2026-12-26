// Resolve beside this script, including for nested pages and offline templates.
const trendsScriptUrl = document.currentScript?.src;

function loadBundledChart() {
  return new Promise((resolve, reject) => {
    const script = document.createElement('script');
    script.src = new URL('chart.umd.min.js', trendsScriptUrl).href;
    script.onload = resolve;
    script.onerror = reject;
    document.head.append(script);
  });
}

document.addEventListener('DOMContentLoaded', async () => {
  document.querySelector('div.header-row:not([role])')?.setAttribute('role', 'banner');
  document.querySelector('div.content-row:not([role])')?.setAttribute('role', 'main');
  document.querySelector('div.footer:not([role])')?.setAttribute('role', 'contentinfo');
  document.querySelector('img.logo:not([alt])')?.setAttribute('alt', 'EESSI');

  const holder = document.getElementById('disk-usage-chart');
  if (!holder) return;
  const url = holder.dataset.trendsJsonUrl || window.TRENDS_JSON_URL || 'trends.json';
  try {
    const response = await fetch(url);
    if (!response.ok) throw new Error();
    const { external_metrics: metrics } = await response.json();
    const disk = metrics?.stratum1_disk_usage;
    if (!disk?.series?.length) {
      holder.textContent = 'No disk usage samples for this period.';
      return;
    }
    const sampled = metrics.sampled_at ?? disk.series[disk.series.length - 1].t;
    const stamp = new Date(sampled * 1000).toISOString();
    // Only static markup goes into innerHTML. Sample data is plain text.
    holder.innerHTML = `
      <div class="chart-summary" id="disk-summary"><strong></strong><span></span></div>
      <p id="disk-freshness"><strong></strong>Last sample <time></time> <span></span></p>
      <div class="chart-canvas-wrap"><canvas id="disk-usage-canvas" role="img"
        aria-label="Stratum 1 disk usage over time" aria-describedby="disk-summary disk-freshness"></canvas></div>`;
    holder.querySelector('#disk-summary strong').textContent = `Latest ${disk.current_human}`;
    holder.querySelector('#disk-summary span').textContent =
      `Observed peak ${disk.max_human_52w} in the ${disk.range_weeks ?? 52}-week window`;
    if (metrics.fallback_from_history) {
      holder.querySelector('#disk-freshness strong').textContent = 'Using saved history. ';
    }
    const time = holder.querySelector('time');
    time.dateTime = time.textContent = stamp;
    const age = holder.querySelector('#disk-freshness span');
    const updateAge = () => { age.textContent = `(${formatAge(Date.now() - sampled * 1000)})`; };
    updateAge();
    window.setInterval(updateAge, 60000);
    try {
      if (!window.Chart) await loadBundledChart();
      renderChart(disk.series);
    } catch {
      holder.querySelector('.chart-canvas-wrap').replaceWith('Chart library unavailable.');
    }
  } catch {
    holder.textContent = 'Disk usage unavailable.';
  }
});

function formatAge(milliseconds) {
  const minutes = Math.floor(milliseconds / 60000);
  if (minutes < 1) return 'less than a minute ago';
  if (minutes < 60) return minutes + ' min ago';
  if (minutes < 1440) return Math.floor(minutes / 60) + ' h ago';
  const days = Math.floor(minutes / 1440);
  return days === 1 ? '1 day ago' : days + ' days ago';
}

function renderChart(series) {
  const points = series.map(point => ({ x: point.t * 1000, y: point.bytes }));
  // A linear axis would pad a single Unix timestamp by years.
  const padding = points.length === 1 ? 60000 : 0;

  new Chart(document.getElementById('disk-usage-canvas'), {
    type: 'line',
    data: {
      datasets: [{
        label: 'Used disk space',
        data: points,
        borderColor: '#4e79a7',
        backgroundColor: 'rgba(78, 121, 167, 0.12)',
        pointBackgroundColor: '#4e79a7',
        pointBorderColor: '#ffffff',
        pointRadius: 2.5,
        pointHoverRadius: 5,
        borderWidth: 2,
        fill: true
      }]
    },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      animation: false,
      parsing: false,
      normalized: true,
      interaction: { mode: 'nearest', intersect: false },
      plugins: {
        decimation: { enabled: true, algorithm: 'min-max' },
        legend: { labels: { usePointStyle: true, boxWidth: 8 } },
        tooltip: {
          callbacks: {
            title: items => items.length ? new Date(items[0].parsed.x).toISOString() : '',
            label: item => item.dataset.label + ': ' + formatBytes(item.parsed.y)
          }
        }
      },
      scales: {
        x: {
          type: 'linear',
          min: points[0].x - padding,
          max: points[points.length - 1].x + padding,
          title: { display: true, text: 'Sample time (UTC)' },
          ticks: {
            maxTicksLimit: 10,
            maxRotation: 0,
            autoSkipPadding: 10,
            callback: formatUtcTick
          }
        },
        y: {
          ticks: { callback: formatBytes },
          title: { display: true, text: 'Used disk space' }
        }
      }
    }
  });
}

function formatUtcTick(value, index, ticks) {
  // Edge ticks can be closer together than the regular interval.
  const gap = Math.min(
    value - (ticks[index - 1]?.value ?? -Infinity),
    (ticks[index + 1]?.value ?? Infinity) - value
  );
  const stamp = new Date(value).toISOString();
  const date = stamp.slice(0, 10);
  if (gap >= 2 * 86400000) return date;
  if (gap >= 3600000) return [date, stamp.slice(11, 16)];
  return [date, stamp.slice(11, gap < 1000 ? 23 : 19)];
}

function formatBytes(bytes) {
  if (bytes >= 1e12) return (bytes / 1e12).toFixed(2) + ' TB';
  if (bytes >= 1e9) return (bytes / 1e9).toFixed(1) + ' GB';
  return Math.round(bytes) + ' B';
}
