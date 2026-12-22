// Minimal DOM supporting Svelte 5 client mount/update/unmount & delegated clicks in node:test suites.

export function installMiniDom(t) {
  class MiniNode {
    constructor(nodeType) {
      this.nodeType = nodeType;
      this.parentNode = null;
      this.childNodes = [];
      this._listeners = new Map();
    }
    get ownerDocument() { return doc; }
    get firstChild() { return this.childNodes[0] ?? null; }
    get lastChild() { return this.childNodes[this.childNodes.length - 1] ?? null; }
    get nextSibling() {
      if (!this.parentNode) return null;
      const i = this.parentNode.childNodes.indexOf(this);
      return i >= 0 ? (this.parentNode.childNodes[i + 1] ?? null) : null;
    }
    get previousSibling() {
      if (!this.parentNode) return null;
      const i = this.parentNode.childNodes.indexOf(this);
      return i > 0 ? this.parentNode.childNodes[i - 1] : null;
    }
    get isConnected() {
      let n = this;
      while (n.parentNode) n = n.parentNode;
      return n === doc.body || n === doc.documentElement;
    }
    appendChild(child) { return this.insertBefore(child, null); }
    insertBefore(child, ref) {
      if (child.nodeType === 11) {
        for (const c of [...child.childNodes]) this.insertBefore(c, ref);
        return child;
      }
      if (child.parentNode) child.parentNode.removeChild(child);
      child.parentNode = this;
      const idx = ref ? this.childNodes.indexOf(ref) : -1;
      if (idx >= 0) this.childNodes.splice(idx, 0, child);
      else this.childNodes.push(child);
      return child;
    }
    removeChild(child) {
      const idx = this.childNodes.indexOf(child);
      if (idx >= 0) this.childNodes.splice(idx, 1);
      child.parentNode = null;
      return child;
    }
    remove() { this.parentNode?.removeChild(this); }
    before(node) { this.parentNode?.insertBefore(node, this); }
    after(node) { this.parentNode?.insertBefore(node, this.nextSibling); }
    append(...nodes) { for (const n of nodes) this.appendChild(n); }
    addEventListener(type, fn) {
      if (!this._listeners.has(type)) this._listeners.set(type, new Set());
      this._listeners.get(type).add(fn);
    }
    removeEventListener(type, fn) { this._listeners.get(type)?.delete(fn); }
    dispatchEvent(ev) {
      ev.target = this;
      ev.composedPath = () => {
        const path = [];
        for (let n = this; n; n = n.parentNode) path.push(n);
        if (this.isConnected) path.push(doc, win);
        return path;
      };
      for (const n of ev.composedPath()) {
        ev.currentTarget = n;
        for (const fn of n._listeners?.get(ev.type) ?? []) fn.call(n, ev);
      }
      return true;
    }
    get textContent() { return this.childNodes.map((c) => c.textContent).join(''); }
    set textContent(v) {
      for (const c of [...this.childNodes]) this.removeChild(c);
      if (v) this.appendChild(new MiniText(String(v)));
    }
  }
  class MiniText extends MiniNode {
    constructor(data) { super(3); this.data = String(data); }
    get nodeValue() { return this.data; }
    set nodeValue(v) { this.data = String(v); }
    get textContent() { return this.data; }
    set textContent(v) { this.data = String(v); }
    cloneNode() { return new MiniText(this.data); }
  }
  class MiniComment extends MiniNode {
    constructor(data = '') { super(8); this.data = String(data); }
    get textContent() { return ''; }
    cloneNode() { return new MiniComment(this.data); }
  }
  class MiniFragment extends MiniNode {
    constructor() { super(11); }
    cloneNode(deep) {
      const f = new MiniFragment();
      if (deep) for (const c of this.childNodes) f.appendChild(c.cloneNode(true));
      return f;
    }
  }
  class MiniElement extends MiniNode {
    constructor(tag) {
      super(1);
      this.tagName = tag.toUpperCase();
      this.nodeName = this.tagName;
      this.attributes = new Map();
      this.classList = {
        toggle: (cls, force) => {
          const set = new Set((this.className || '').split(/\s+/).filter(Boolean));
          if (force === undefined ? !set.has(cls) : force) set.add(cls); else set.delete(cls);
          this.className = [...set].join(' ');
        },
        add: (...cs) => cs.forEach((c) => this.classList.toggle(c, true)),
        remove: (...cs) => cs.forEach((c) => this.classList.toggle(c, false)),
        contains: (c) => (this.className || '').split(/\s+/).includes(c),
      };
    }
    get className() { return this.attributes.get('class') ?? ''; }
    set className(v) { this.attributes.set('class', String(v)); }
    getAttribute(k) { return this.attributes.has(k) ? this.attributes.get(k) : null; }
    setAttribute(k, v) { this.attributes.set(k, String(v)); }
    removeAttribute(k) { this.attributes.delete(k); }
    cloneNode(deep) {
      const el = new MiniElement(this.tagName);
      for (const [k, v] of this.attributes) el.attributes.set(k, v);
      if (deep) for (const c of this.childNodes) el.appendChild(c.cloneNode(true));
      return el;
    }
    querySelectorAll(tag) {
      const out = [];
      const want = tag.toUpperCase();
      const walk = (n) => {
        for (const c of n.childNodes) {
          if (c.nodeType === 1 && c.tagName === want) out.push(c);
          walk(c);
        }
      };
      walk(this);
      return out;
    }
    click() { this.dispatchEvent({ type: 'click', bubbles: true, cancelable: true }); }
  }
  function parseHtmlToFragment(html) {
    const root = new MiniFragment();
    const stack = [root];
    const re = /<!--([\s\S]*?)-->|<!>|<\/([a-zA-Z0-9-]+)\s*>|<([a-zA-Z0-9-]+)([^>]*?)(\/?)>|([^<]+)/g;
    let m;
    while ((m = re.exec(html))) {
      const cur = stack[stack.length - 1];
      if (m[1] !== undefined) cur.appendChild(new MiniComment(m[1]));
      else if (m[0] === '<!>') cur.appendChild(new MiniComment(''));
      else if (m[2]) { if (stack.length > 1) stack.pop(); }
      else if (m[3]) {
        const el = new MiniElement(m[3]);
        const attrRe = /([a-zA-Z0-9_:-]+)(?:="([^"]*)")?/g;
        let am;
        while ((am = attrRe.exec(m[4] || ''))) el.setAttribute(am[1], am[2] ?? '');
        cur.appendChild(el);
        if (!m[5] && !['INPUT', 'IMG', 'BR', 'HR'].includes(el.tagName)) stack.push(el);
      } else if (m[6]) cur.appendChild(new MiniText(m[6]));
    }
    return root;
  }
  class MiniTemplate extends MiniElement {
    constructor() { super('template'); this.content = new MiniFragment(); }
    set innerHTML(v) { this.content = parseHtmlToFragment(v); }
  }
  const doc = Object.assign(new MiniNode(9), {
    documentElement: new MiniElement('html'),
    body: new MiniElement('body'),
    createElement: (tag) => (tag.toLowerCase() === 'template' ? new MiniTemplate() : new MiniElement(tag)),
    createTextNode: (text) => new MiniText(text),
    createComment: (text) => new MiniComment(text),
    createDocumentFragment: () => new MiniFragment(),
    importNode: (n, deep) => n.cloneNode(deep),
  });
  doc.documentElement.appendChild(doc.body);
  const win = Object.assign(new MiniNode(0), { document: doc });

  const prevGlobals = {
    document: globalThis.document,
    window: globalThis.window,
    Node: globalThis.Node,
    Element: globalThis.Element,
    HTMLElement: globalThis.HTMLElement,
    Text: globalThis.Text,
    Comment: globalThis.Comment,
    DocumentFragment: globalThis.DocumentFragment,
  };
  Object.assign(globalThis, {
    document: doc,
    window: win,
    Node: MiniNode,
    Element: MiniElement,
    HTMLElement: MiniElement,
    Text: MiniText,
    Comment: MiniComment,
    DocumentFragment: MiniFragment,
  });
  const restore = () => Object.assign(globalThis, prevGlobals);
  if (t?.after) t.after(restore);

  return {
    doc,
    win,
    MiniNode,
    MiniText,
    MiniComment,
    MiniFragment,
    MiniElement,
    MiniTemplate,
    restore,
  };
}
