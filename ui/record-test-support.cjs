const fs = require('node:fs');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const section = (start, end) => html.slice(html.indexOf(start), html.indexOf(end, html.indexOf(start)));
const recordSource = [
  "const catalogs={}, language='en',locale=undefined;",
  section('function uiText(', 'function languagePicker('),
  section('const ui={', '// Optional records/searchRecords'),
  section('const empName=', 'function rememberEmployeeLabel('),
  section('function fieldFailText(', '// fail-text:end'),
  section('function fieldInput(', '// Saved records open'),
  section('function sameFormValue(', '// The fields a move asks for'),
].join('\n');

function recordDom() {
  const document = {};
  class Element {
    children = [];
    dataset = {};
    attrs = {};
    events = new Map();
    capture = new Map();
    className = '';
    style = new Map();
    value = '';
    constructor(tag) {
      this.tagName = tag.toUpperCase();
      this.style.setProperty = this.style.set.bind(this.style);
      if (tag === 'input' || tag === 'textarea') this.selectionStart = this.selectionEnd = 0;
    }
    classList = {
      contains: name => this.className.split(' ').includes(name),
      add: name => { if (!this.classList.contains(name)) this.className += ' ' + name; },
      remove: name => { this.className = this.className.split(' ').filter(s => s !== name).join(' '); },
      toggle: (name, on) => on ? this.classList.add(name) : this.classList.remove(name),
    };
    setAttribute(key, value) {
      this.attrs[key] = value;
      if (key === 'id' || key === 'type') this[key] = value;
      if (key === 'hidden') this.hidden = true;
    }
    getAttribute(key) { return this.attrs[key] ?? null; }
    removeAttribute(key) { delete this.attrs[key]; }
    get parentElement() { return this.parent; }
    get isConnected() { return this === document.body || !!this.parent?.isConnected; }
    get childNodes() { return this.children; }
    get firstChild() { return this.children[0]; }
    get options() { return this.children; }
    get textContent() { return this.children.map(n => n instanceof Element ? n.textContent : n).join(''); }
    set textContent(value) { this.replaceChildren(value); }
    matches(css) {
      return css.split(',').some(selector => {
        if (selector === '[inert]') return this.inert;
        const attr = /^\[([\w-]+)=([^\]]+)\]$/.exec(selector);
        if (attr) return this.getAttribute(attr[1]) === attr[2];
        if (selector[0] === '.') return this.classList.contains(selector.slice(1));
        if (selector[0] === '#') return this.id === selector.slice(1);
        return this.tagName.toLowerCase() === selector;
      });
    }
    closest(css) { return this.matches(css) ? this : this.parent?.closest(css); }
    querySelectorAll(css) {
      return this.children.filter(n => n instanceof Element).flatMap(n =>
        [...(n.matches(css) ? [n] : []), ...n.querySelectorAll(css)]);
    }
    querySelector(css) { return this.querySelectorAll(css)[0] || null; }
    contains(other) { return other === this || !!other?.parent && this.contains(other.parent); }
    insertBefore(n, next) {
      if (n instanceof Element) { n.remove(); n.parent = this; }
      this.children.splice(next ? this.children.indexOf(next) : this.children.length, 0, n);
    }
    append(...nodes) { for (const n of nodes) this.insertBefore(n, null); }
    prepend(...nodes) { const first = this.firstChild; for (const n of nodes) this.insertBefore(n, first); }
    replaceChildren(...nodes) {
      for (const n of this.children) if (n instanceof Element) n.parent = null;
      this.children = []; this.append(...nodes);
    }
    replaceWith(next) { this.parent.insertBefore(next, this); this.remove(); }
    remove() { if (this.parent) { this.parent.children.splice(this.parent.children.indexOf(this), 1); this.parent = null; } }
    addEventListener(type, fn, capture) {
      const events = capture === true ? this.capture : this.events;
      events.set(type, [...(events.get(type) || []), fn]);
    }
    setSelectionRange(start, end) { this.selectionStart = start; this.selectionEnd = end; }
    focus() {
      const old = document.activeElement;
      document.activeElement = this;
      if (old && old !== this) old.dispatch('focusout', {relatedTarget: this});
    }
    dispatch(type, props = {}) {
      const event = {target: this, defaultPrevented: false, stopped: false, ...props,
        preventDefault() { this.defaultPrevented = true; }, stopPropagation() { this.stopped = true; },
        stopImmediatePropagation() { this.stopped = true; }};
      const path = [];
      for (let n = this; n; n = n.parent) path.unshift(n);
      for (const n of path) {
        for (const fn of n.capture.get(type) || []) {
          fn(event);
          if (event.stopped) return;
        }
      }
      let result;
      for (let n = this; n && !event.stopped; n = n.parent) {
        // Browsers have no onfocusin and no onfocusout.
        if (n['on' + type] && !/^focus(in|out)$/.test(type)) result = n['on' + type](event);
        for (const fn of n.events.get(type) || []) fn(event);
      }
      if (type === 'keydown' && this.tagName === 'TEXTAREA' && event.key === 'Enter' &&
          !event.defaultPrevented && !event.ctrlKey && !event.metaKey) {
        this.value += '\n';
        this.dispatch('input');
      }
      return result;
    }
    dispatchEvent(event) { return this.dispatch(event.type); }
    click() {
      const result = this.dispatch('click');
      return this.type === 'submit' ? this.closest('form').dispatch('submit') : result;
    }
    scrollIntoView() {}
    getClientRects() { return []; }
  }
  const $ = (tag, props, value) => {
    const el = new Element(tag);
    if (props) Object.assign(el, props);
    if (value != null) el.textContent = value;
    return el;
  };
  const main = $('main');
  document.body = $('body');
  document.body.append(main);
  document.addEventListener = document.body.addEventListener.bind(document.body);
  document.createElementNS = (_, tag) => $(tag);
  document.getElementById = id => document.body.querySelector('#' + id);
  return {document, main, $};
}

module.exports = {section, recordSource, recordDom};
