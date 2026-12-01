/**
 * Defauts de mise en page du document courant (voir responsive.spec.ts).
 * Execute dans le navigateur par `page.evaluate` : aucun import, seulement le DOM.
 */
export function layoutIssues(isMobile: boolean): string[] {
  const issues: string[] = [];
  const vw = document.documentElement.clientWidth;
  const vh = window.innerHeight;
  const styles = new Map<Element, CSSStyleDeclaration>();
  const css = (el: Element) => {
    let s = styles.get(el);
    if (!s) styles.set(el, (s = getComputedStyle(el)));
    return s;
  };
  const describe = (el: Element) => {
    const label = el.getAttribute("aria-label") ?? (el.textContent ?? "").replace(/\s+/g, " ").trim().slice(0, 50);
    return `<${el.tagName.toLowerCase()}> « ${label} »`;
  };
  // Masque pour tous, ou reserve aux lecteurs d'ecran (boite de 1 px qui coupe son contenu, quelle que soit la classe).
  const srOnly = (el: Element) => {
    for (let p: Element | null = el; p; p = p.parentElement) {
      const s = css(p);
      if (s.overflow !== "visible" && parseFloat(s.width) <= 1 && parseFloat(s.height) <= 1) return true;
    }
    return false;
  };
  // Contenu d'un <details> ferme (hors <summary>) : non affiche, meme si son style calcule le laisse croire.
  const hiddenForAll = (el: Element) => Boolean(el.closest("[aria-hidden='true'], [inert], .sr-only, details:not([open]) > :not(summary)")) || srOnly(el);
  // Rendu visible (le texte peut deborder d'une boite de largeur nulle : il se voit quand meme).
  const painted = (el: Element) => {
    for (let p: Element | null = el; p; p = p.parentElement) {
      const s = css(p);
      if (s.display === "none" || s.visibility === "hidden" || Number(s.opacity) === 0) return false;
    }
    return true;
  };
  const shown = (el: Element) => {
    if (!painted(el)) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const scrollsX = (p: Element) => ["auto", "scroll"].includes(css(p).overflowX);
  const clipsX = (p: Element) => ["hidden", "clip"].includes(css(p).overflowX);
  // Ancetres (et l'element lui-meme) qui coupent leur contenu.
  const clippers = (el: Element) => {
    const chain: Element[] = [];
    for (let p: Element | null = el; p && p !== document.documentElement; p = p.parentElement) {
      const s = css(p);
      if (s.overflowX !== "visible" || s.overflowY !== "visible") chain.push(p);
      if (s.position === "fixed") break;
    }
    return chain;
  };

  if (document.documentElement.scrollWidth > vw + 1) issues.push(`la page défile horizontalement (${document.documentElement.scrollWidth} px pour ${vw} px)`);

  const report = new Set<string>();
  const add = (kind: string, msg: string) => {
    if ([...report].filter((r) => r.startsWith(kind)).length < 6) report.add(`${kind} ${msg}`);
  };

  // 1. Controles et images qui sortent du viewport ou que leur conteneur rogne.
  for (const el of Array.from(document.body.querySelectorAll("button, a, input, select, textarea, img, svg, [role='tab'], [role='button']"))) {
    if (hiddenForAll(el) || !shown(el) || el.closest("svg") !== el && el.closest("svg")) continue;
    const r = el.getBoundingClientRect();
    for (const p of clippers(el)) {
      if (p === el) continue;
      const pr = p.getBoundingClientRect();
      if (r.right <= pr.right + 1 && r.left >= pr.left - 1) continue;
      if (scrollsX(p)) break; // zone qui defile : contenu atteignable
      if (clipsX(p)) add("rogné :", `${describe(el)} coupé par ${describe(p)}`);
      break;
    }
    if (r.right > vw + 1 || r.left < -1) {
      if (!clippers(el).some((p) => p !== el && scrollsX(p))) add("hors écran :", `${describe(el)} (${Math.round(r.left)}→${Math.round(r.right)} px)`);
    }
  }

  // 2. Textes : rognes, hors ecran, mots coupes, chevauchements.
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  const boxes: { rect: DOMRect; el: Element; layer: Element | null }[] = [];
  // Calque d'un texte : son ancetre fixe (fenetre, tiroir, menu, barre d'onglets) ; un calque recouvre la page par conception.
  const layerOf = (el: Element) => {
    for (let p: Element | null = el; p; p = p.parentElement) if (css(p).position === "fixed") return p;
    return null;
  };
  const range = document.createRange();
  for (let n = walker.nextNode(); n; n = walker.nextNode()) {
    const value = n.textContent ?? "";
    const el = n.parentElement;
    if (!el || !value.trim() || ["SCRIPT", "STYLE", "TITLE", "OPTION", "NOSCRIPT"].includes(el.tagName) || hiddenForAll(el) || !painted(el)) continue;
    const style = css(el);
    const chain = clippers(el);
    const ellipsis = chain.some((p) => css(p).textOverflow === "ellipsis");
    range.selectNodeContents(n);
    const rects = Array.from(range.getClientRects()).filter((r) => r.width > 1 && r.height > 1);
    for (const r of rects) {
      let [l, t, rt, b] = [r.left, r.top, r.right, r.bottom];
      let cutBy: Element | null = null;
      let scrolled = false;
      for (const p of chain) {
        const pr = p.getBoundingClientRect();
        if (!ellipsis && !scrolled && clipsX(p) && (r.right > pr.right + 1 || r.left < pr.left - 1) && Math.min(r.right, pr.right) > Math.max(r.left, pr.left)) cutBy ??= p;
        if (scrollsX(p)) scrolled = true;
        [l, t, rt, b] = [Math.max(l, pr.left), Math.max(t, pr.top), Math.min(rt, pr.right), Math.min(b, pr.bottom)];
      }
      if (cutBy) add("rogné :", `texte « ${value.trim().slice(0, 40)} » coupé par ${describe(cutBy)}`);
      if (!scrolled && !ellipsis && (r.right > vw + 1 || r.left < -1)) add("hors écran :", `texte « ${value.trim().slice(0, 40)} » (${Math.round(r.left)}→${Math.round(r.right)} px)`);
      [l, t, rt, b] = [Math.max(l, 0), Math.max(t, 0), Math.min(rt, vw), Math.min(b, vh)];
      if (rt - l > 1 && b - t > 1) boxes.push({ rect: new DOMRect(l, t, rt - l, b - t), el, layer: layerOf(el) });
    }
    // Mot coupe d'une ligne a l'autre (hors code, ou la coupure des longs jetons est voulue).
    if (rects.length > 1 && !/mono/i.test(style.fontFamily)) {
      for (const m of value.matchAll(/\p{L}{4,}/gu)) {
        range.setStart(n, m.index);
        range.setEnd(n, m.index + m[0].length);
        const tops = new Set(Array.from(range.getClientRects()).filter((r) => r.width > 0).map((r) => Math.round(r.top)));
        if (tops.size > 1) add("mot coupé :", `« ${m[0]} » dans ${describe(el)}`);
      }
    }
  }
  for (let i = 0; i < boxes.length; i++) {
    for (let j = i + 1; j < boxes.length; j++) {
      const a = boxes[i]!;
      const b = boxes[j]!;
      if (a.el === b.el || a.el.contains(b.el) || b.el.contains(a.el) || a.layer !== b.layer) continue;
      const w = Math.min(a.rect.right, b.rect.right) - Math.max(a.rect.left, b.rect.left);
      const h = Math.min(a.rect.bottom, b.rect.bottom) - Math.max(a.rect.top, b.rect.top);
      if (w > 3 && h > 3) add("superposés :", `${describe(a.el)} / ${describe(b.el)}`);
    }
  }

  // 3. Champs de saisie : 16 px au moins sur mobile, sinon iOS zoome au focus.
  if (isMobile) {
    for (const el of Array.from(document.querySelectorAll("input, textarea, select"))) {
      if (["checkbox", "radio", "hidden", "range", "file"].includes((el as HTMLInputElement).type) || hiddenForAll(el) || !shown(el)) continue;
      const size = parseFloat(css(el).fontSize);
      if (size < 16) add("champ < 16 px :", `${describe(el)} en ${size} px`);
    }
  }
  return [...issues, ...report];
}
