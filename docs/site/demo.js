(() => {
  'use strict';
  const $ = id => document.getElementById(id);
  const scenario = $('scenario');
  const draft = $('draft');
  const canvas = $('canvas');
  const status = $('status');
  const files = ['Release notes.md', 'Workshop agenda.pdf', 'Release checklist.txt', 'Design brief.pdf'];
  const scenes = {
    note: {
      app: 'Notes', label: 'Note text', example: 'Try the new Linux build on Wayland.\nCheck the keyboard shortcuts.',
      icon: 'M5 3h14v13l-5 5H5ZM14 21v-5h5M9 8h6m-6 4h4',
      target: 'note editor', verb: 'Type the note', result: 'Note written in the demo only.'
    },
    files: {
      app: 'Files', label: 'File name or keyword', example: 'release',
      icon: 'M3 6a2 2 0 0 1 2-2h5l3 3h6a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2ZM3 10h18',
      target: 'search field', verb: 'Search the sample folder'
    },
    todo: {
      app: 'Tasks', label: 'To-do text', example: 'Review the PipeWire capture changes',
      icon: 'M19 12v6a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h9M8 10l4 4L21 5',
      target: 'new task field', verb: 'Add the to-do', result: 'To-do added to the simulated list.'
    }
  };
  const history = [];
  const drafts = Object.fromEntries(Object.entries(scenes).map(([key, value]) => [key, value.example]));
  let run = null;

  function element(tag, text, className) {
    const node = document.createElement(tag);
    node.textContent = text;
    if (className) node.className = className;
    return node;
  }

  function draw(text = '') {
    canvas.replaceChildren();
    canvas.scrollTop = 0;
    switch (scenario.value) {
      case 'note': {
        canvas.append(element('h3', 'Field notes'), element('p', text, 'paper input-target'));
        break;
      }
      case 'files': {
        canvas.append(element('p', text || 'Search documents', 'query input-target'));
        const found = files.filter(file => file.toLowerCase().includes(text.toLowerCase()));
        for (const file of found) canvas.append(element('div', file, 'file'));
        if (!found.length) canvas.append(element('p', 'No matches', 'no-match'));
        return found.length;
      }
      case 'todo':
        canvas.append(element('h3', 'Today'), element('div', 'Test the offline demo', 'item checked'),
          element('div', 'Read the release notes', 'item'), element('div', text || 'New task', 'item input-target'));
    }
  }

  function prepare() {
    const scene = scenes[scenario.value];
    if (draft.value !== drafts[scenario.value]) draft.value = drafts[scenario.value];
    draft.setCustomValidity('');
    $('prompt').textContent = scene.label;
    $('app-name').textContent = scene.app;
    $('app-icon').setAttribute('d', scene.icon);
    $('desktop').dataset.scene = scenario.value;
    $('desktop').dataset.step = '0';
    $('receipts').replaceChildren();
    $('log').hidden = true;
    $('log').open = false;
    $('activity').textContent = 'Waiting for a demo run';
    status.textContent = 'Ready';
    draw();
  }

  function controls(running) {
    $('demo').classList.toggle('running', running);
    draft.readOnly = running;
    for (const button of [scenario, $('reset'), $('history-tab')]) button.disabled = running;
    $('run').hidden = $('keyhint').hidden = running;
    $('stop').hidden = $('skip').hidden = !running;
  }

  function finish(outcome) {
    clearTimeout(run.timer);
    status.textContent = outcome;
    if (outcome === 'Stopped') $('activity').textContent = 'Stopped. Nothing left this page.';
    history.unshift({scene: scenario.value, text: run.text, outcome, log: [...run.log]});
    history.length = Math.min(history.length, 20);
    run = null;
    controls(false);
    $('run').focus({preventScroll: true});
  }

  function advance(instant = false) {
    const scene = scenes[scenario.value];
    const actions = [`Preview the task in ${scene.app}`, `Move to the ${scene.target}`,
      `Click the ${scene.target}`, scene.verb, scene.result];
    const step = run.log.length + 1;
    $('desktop').dataset.step = step;
    if (step === 4) run.matches = draw(run.text);
    if (step === 5 && scenario.value === 'files') {
      actions[4] = run.matches ? `${run.matches} matching file${run.matches === 1 ? '' : 's'} in the sample folder.` : 'No matches in the sample folder.';
    }
    const message = actions[step - 1];
    $('activity').textContent = message;
    run.log.push(message);
    $('receipts').append(element('li', message));
    $('count').textContent = `${step} of 5`;
    if (step === 5) finish('Complete');
    else if (!instant) run.timer = setTimeout(advance, step === 4 ? 1000 : 700);
  }

  function stop() {
    if (run) finish('Stopped');
  }

  $('composer').addEventListener('submit', event => {
    event.preventDefault();
    if (run) return;
    const text = draft.value.trim();
    if (!text) {
      draft.setCustomValidity('Enter some text for this demo.');
      draft.reportValidity();
      return;
    }
    prepare();
    run = {text, log: []};
    controls(true);
    $('log').hidden = false;
    status.textContent = 'Running';
    $('stop').focus({preventScroll: true});
    advance();
    $('desktop').scrollIntoView({block: 'nearest'});
  });
  draft.addEventListener('input', () => {
    drafts[scenario.value] = draft.value;
    draft.setCustomValidity('');
    if (status.textContent !== 'Ready') prepare();
  });
  scenario.addEventListener('change', prepare);
  $('reset').onclick = () => {
    drafts[scenario.value] = scenes[scenario.value].example;
    prepare();
    draft.focus();
  };
  $('stop').onclick = stop;
  $('skip').onclick = () => {
    if (!run) return;
    clearTimeout(run.timer);
    while (run) advance(true);
  };
  document.addEventListener('keydown', event => {
    if (event.isComposing || event.repeat) return;
    if (event.key === 'Escape' && run) stop();
    if ((event.ctrlKey || event.metaKey) && event.key === 'Enter' && !run && $('work').contains(event.target)) {
      event.preventDefault();
      $('composer').requestSubmit();
    }
  });

  function showHistory(open) {
    $('work').hidden = open;
    $('history').hidden = !open;
    $('history-tab').setAttribute('aria-pressed', String(open));
    $('work-tab').setAttribute('aria-pressed', String(!open));
    if (open) {
      $('search').value = '';
      filter();
      $('search').focus({preventScroll: true});
    }
  }

  function filter() {
    const query = $('search').value.trim().toLowerCase();
    $('runs').replaceChildren();
    for (const item of history) {
      const app = scenes[item.scene].app;
      if (!`${app} ${item.text} ${item.outcome}`.toLowerCase().includes(query)) continue;
      const row = element('li', '');
      const details = element('details', '');
      const summary = element('summary', '');
      summary.append(element('span', `${app} · ${item.outcome} · ${item.log.length}/5`), element('p', item.text));
      const steps = element('ol', '');
      for (const message of item.log) steps.append(element('li', message));
      details.append(summary, steps);
      const load = element('button', 'Load');
      load.onclick = () => {
        scenario.value = item.scene;
        drafts[item.scene] = item.text;
        prepare();
        showHistory(false);
        draft.focus();
      };
      row.append(details, load);
      $('runs').append(row);
    }
    $('empty').hidden = $('runs').childElementCount > 0;
    $('empty').textContent = history.length ? 'No matching runs.' : 'Run a demo to see its steps here.';
    $('clear-history').disabled = !history.length || Boolean(query);
  }
  $('work-tab').onclick = () => showHistory(false);
  $('history-tab').onclick = () => showHistory(true);
  $('search').oninput = filter;
  $('clear-history').onclick = () => {
    if (!confirm('Clear all demo runs in this tab?')) return;
    history.length = 0;
    filter();
  };
  prepare();
  $('demo').hidden = false;
})();
