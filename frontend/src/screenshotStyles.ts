interface Branch { base: string; pseudo: string; selector: string; property: string; token: string }
interface Rule {
  parent: CSSStyleSheet | CSSGroupingRule; index: number; header: string; raw: string;
  declarations: string | null; branches: Branch[]; children: Rule[]; condition: boolean | null;
}

/** Split selector lists without splitting quoted values or functional selectors. */
export function screenshotSelectors(selector: string): string[] {
  const parts: string[] = [];
  let depth = 0, brackets = 0, quote = "", start = 0;
  for (let i = 0; i < selector.length; i++) {
    const char = selector[i];
    if (char === "\\") { i++; continue; }
    if (quote) { if (char === quote) quote = ""; continue; }
    if (char === '"' || char === "'") { quote = char; continue; }
    if (char === "(") depth++;
    if (char === ")") depth--;
    if (char === "[") brackets++;
    if (char === "]") brackets--;
    if (char === "," && !depth && !brackets) { parts.push(selector.slice(start, i).trim()); start = i + 1; }
  }
  parts.push(selector.slice(start).trim());
  return parts;
}

function splitPseudo(selector: string): [string, string] {
  let depth = 0, brackets = 0, quote = "";
  for (let i = 0; i < selector.length; i++) {
    const char = selector[i];
    if (char === "\\") { i++; continue; }
    if (quote) { if (char === quote) quote = ""; continue; }
    if (char === '"' || char === "'") { quote = char; continue; }
    if (char === "(") depth++;
    if (char === ")") depth--;
    if (char === "[") brackets++;
    if (char === "]") brackets--;
    if (char !== ":" || depth || brackets) continue;
    const legacy = /^:(before|after|first-letter|first-line)(?![-\w])/.test(selector.slice(i));
    if (selector[i + 1] === ":" || legacy) return [selector.slice(0, i).trim(), (legacy ? ":" : "") + selector.slice(i)];
  }
  return [selector, ""];
}

/** Freeze native selector matches, not computed values or synthetic pseudo DOM. */
export function screenshotStyles(doc: Document, copies: Map<Element, Element>): void {
  const win = doc.defaultView as Window & typeof globalThis;
  const attribute = "data-reader-style-" + Math.random().toString(36).slice(2);
  const branches: Branch[] = [];
  const adopted = Array.from(doc.adoptedStyleSheets);
  const collect = (parent: CSSStyleSheet | CSSGroupingRule): Rule[] => Array.from(parent.cssRules, (rule, index) => {
    const style = rule as CSSStyleRule;
    const local = typeof style.selectorText === "string" ? screenshotSelectors(style.selectorText).map(selector => {
      const [base, pseudo] = splitPseudo(selector);
      const token = "r" + branches.length;
      const branch = { base, pseudo, selector, token, property: "--" + attribute + "-" + token };
      branches.push(branch);
      return branch;
    }) : [];
    let condition: boolean | null = null;
    if (rule.type === CSSRule.MEDIA_RULE) condition = win.matchMedia((rule as CSSMediaRule).conditionText).matches;
    if (rule.type === CSSRule.SUPPORTS_RULE) condition = win.CSS.supports((rule as CSSSupportsRule).conditionText);
    return {
      parent, index, raw: rule.cssText, header: rule.cssText.slice(0, rule.cssText.indexOf("{")),
      declarations: local.length ? style.style.cssText : null, branches: local, condition,
      children: "cssRules" in rule ? collect(rule as CSSGroupingRule) : [],
    };
  });
  const sheets = [...doc.styleSheets, ...adopted].map(sheet => ({ sheet, rules: collect(sheet) }));
  const propertySheet = new win.CSSStyleSheet();
  propertySheet.replaceSync(branches.map(branch => "@property " + branch.property + '{syntax:"<integer>";inherits:false;initial-value:0}').join(""));
  const fallback: string[] = [];
  const inserted: { parent: CSSStyleSheet | CSSGroupingRule; rule: CSSRule }[] = [];
  const add = (rules: Rule[]) => {
    for (const entry of [...rules].reverse()) {
      for (const branch of entry.branches) {
        const index = entry.parent.insertRule(branch.selector + "{" + branch.property + ":1!important}", entry.index + 1);
        inserted.push({ parent: entry.parent, rule: entry.parent.cssRules[index] });
      }
      add(entry.children);
    }
  };
  try {
    // Non-inheriting markers let the browser resolve namespaces, nesting, scope,
    // selector state, and conditional rules without a second selector engine.
    doc.adoptedStyleSheets = [...adopted, propertySheet];
    sheets.forEach(sheet => add(sheet.rules));
    const byPseudo = new Map<string, Branch[]>();
    for (const branch of branches) {
      const group = byPseudo.get(branch.pseudo) || [];
      group.push(branch);
      byPseudo.set(branch.pseudo, group);
    }
    for (const [source, clone] of copies) {
      const tokens: string[] = [];
      const native = win.getComputedStyle(source);
      const paint: string[] = [];
      if (native.textDecorationLine && native.textDecorationLine !== "none") paint.push("text-decoration-line:" + native.textDecorationLine);
      if (source.namespaceURI === "http://www.w3.org/1999/xhtml" && source.matches(":any-link")) paint.push("color:" + native.color);
      if (paint.length) {
        const token = "u" + fallback.length; tokens.push(token);
        fallback.push(":where([" + attribute + '~="' + token + '"]){' + paint.join(";") + "}");
      }
      for (const [pseudo, group] of byPseudo) {
        const style = win.getComputedStyle(source, pseudo || null);
        for (const branch of group) if (style.getPropertyValue(branch.property).trim() === "1") tokens.push(branch.token);
      }
      if (tokens.length) clone.setAttribute(attribute, tokens.join(" "));
    }
    const serialize = (rules: Rule[]): string => rules.map(entry => {
      if (entry.condition === false) return "";
      if (entry.declarations !== null) {
        const selector = entry.branches.map(branch => {
          const match = ':where([' + attribute + '~="' + branch.token + '"])';
          // The original arm preserves specificity; the zero-specificity arm and
          // guard bind the rule to exactly its original native matches.
          return ":is(" + (branch.base || "*") + "," + match + ")" + match + branch.pseudo;
        }).join(",");
        return selector + "{" + entry.declarations + serialize(entry.children) + "}";
      }
      if (entry.children.length) {
        const children = serialize(entry.children);
        return entry.condition === true ? children : entry.header + "{" + children + "}";
      }
      return entry.raw;
    }).join("");
    for (const { sheet, rules } of sheets) {
      let target = sheet.ownerNode && copies.get(sheet.ownerNode as Element);
      if (!target) { target = doc.createElement("style"); copies.get(doc.head)!.append(target); }
      const active = !sheet.disabled && win.matchMedia(sheet.media.mediaText || "all").matches;
      target.removeAttribute("media");
      target.textContent = active ? serialize(rules) : "";
    }
    // SVG image documents suppress hyperlink UA styling. Keep native paint
    // defaults below every author layer instead of replaying tag-specific CSS.
    const ua = doc.createElement("style");
    ua.textContent = "@layer " + attribute + "{" + fallback.join("") + "}";
    copies.get(doc.head)!.prepend(ua);
  } finally {
    for (const entry of inserted.reverse()) {
      const index = Array.from(entry.parent.cssRules).indexOf(entry.rule);
      if (index >= 0) entry.parent.deleteRule(index);
    }
    doc.adoptedStyleSheets = adopted;
  }
}
