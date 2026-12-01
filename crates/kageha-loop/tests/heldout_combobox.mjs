// Distinct widget layouts for the live browser release gate. A site save
// contains only option choices committed by the widget's own event handlers.
export const heldoutStyles = ["portal", "keyboard", "inline"];

export function heldoutCombobox(style, rows, saved) {
  const keyboard = style === "keyboard";
  const popup = id => `<div id="suggestions-${id}" role="listbox" hidden></div>`;
  const field = ([id, name]) => `<section>
    <label for="lookup-${id}">${name}</label>
    <input id="lookup-${id}" role="combobox" autocomplete="off" aria-autocomplete="list"
      ${keyboard ? "aria-owns" : "aria-controls"}="suggestions-${id}" aria-expanded="false"
      ${keyboard ? `aria-describedby="choice-${id}"` : ""}>
    ${keyboard ? `<span role="status" id="choice-${id}">${saved[id] ?? "No selection"}</span>` :
      `<output for="lookup-${id}" id="choice-${id}">${saved[id] ?? "No selection"}</output>`}
    ${style === "inline" ? popup(id) : ""}
  </section>`;
  return `<!doctype html><html lang="en"><title>Membership profile</title>
    <h1>Membership profile</h1><p>Search for and select one catalog entry for each field.</p>
    <form>${rows.map(field).join("")}<button id="commit">Save profile</button></form>
    <p id="saved-state" role="status">${Object.keys(saved).length ? "Saved" : "Editing"}</p>
    ${style !== "inline" ? `<aside>${rows.map(([id]) => popup(id)).join("")}</aside>` : ""}
    <style>[role=option]{padding:.3rem}.current{background:#e5edff}${keyboard ? "[role=option]{pointer-events:none}" : ""}</style>
    <script>
      const chosen = ${JSON.stringify(saved)};
      const style = ${JSON.stringify(style)};
      for (const [id, fieldName, alternate, expected] of ${JSON.stringify(rows)}) {
        const input = document.getElementById('lookup-' + id);
        const display = document.getElementById('choice-' + id);
        const results = document.getElementById('suggestions-' + id);
        const options = [expected, expected + ' (Archived)'];
        let timer, active = -1;
        const close = () => {
          active = -1;
          results.hidden = true;
          input.setAttribute('aria-expanded','false');
          input.removeAttribute('aria-activedescendant');
        };
        const choose = index => {
          if (!results.children[index]) return;
          chosen[id] = results.children[index].textContent;
          display.textContent = chosen[id];
          input.value = '';
          close();
        };
        input.addEventListener('input', () => {
          clearTimeout(timer);
          input.setAttribute('aria-expanded','true');
          input.removeAttribute('aria-activedescendant');
          results.hidden = false;
          results.setAttribute('aria-busy','true');
          active = -1;
          const query = input.value.trim().toLowerCase();
          timer = setTimeout(() => {
            results.replaceChildren();
            options.filter(text => query.length && (text.toLowerCase().includes(query) ||
              query === alternate.toLowerCase())).forEach((text, index) => {
              const option = document.createElement('div');
              option.id = 'row-' + id + '-' + index;
              option.setAttribute('role','option');
              option.textContent = text;
              option.onpointerdown = event => event.preventDefault();
              option.onclick = () => choose(index);
              results.append(option);
            });
            results.removeAttribute('aria-busy');
          }, style === 'inline' ? 30 : 230);
        });
        input.addEventListener('keydown', event => {
          if (event.key === 'Escape') close();
          if (results.hidden || results.getAttribute('aria-busy') === 'true') return;
          if (event.key === 'ArrowDown' && results.children.length) {
            event.preventDefault();
            active = (active + 1) % results.children.length;
            [...results.children].forEach((option, index) => {
              option.classList.toggle('current',index === active);
              option.setAttribute('aria-selected',String(index === active));
            });
            input.setAttribute('aria-activedescendant',results.children[active].id);
          }
          if (event.key === 'Enter') { event.preventDefault(); choose(active); }
        });
      }
      document.querySelector('form').addEventListener('submit', async event => {
        event.preventDefault();
        if (Object.keys(chosen).length !== ${rows.length}) {
          document.getElementById('saved-state').textContent = 'Select every field before saving';
          return;
        }
        const response = await fetch(location.href,{method:'POST',body:JSON.stringify(chosen)});
        if (response.ok) document.getElementById('saved-state').textContent = 'Saved';
      });
    </script>`;
}
