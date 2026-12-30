import catalog from "./translations.json" with {type: "json"};

const names = new Map([
  ["zh", "schinese"], ["es", "spanish"], ["fr", "french"], ["ru", "russian"],
]);
const languages = new Map([
  ["schinese", "zh-CN"], ["spanish", "es"], ["latam", "es"], ["french", "fr"], ["russian", "ru"],
]);

// Only normalize the host's interface locale. Never modify game metadata.
export function interfaceLanguage(value) {
  const tag = typeof value === "string" ? value.trim().toLowerCase().replaceAll("_", "-") : "";
  if (tag === "sc-schinese") return "schinese";
  if (/^zh-(hant|tw|hk|mo)(-|$)/.test(tag)) return "tchinese";
  return names.get(tag.split("-")[0]) ?? (tag || "english");
}

export function translator(language, messages) {
  const table = catalog[languages.get(interfaceLanguage(language))];
  return key => {
    const override = messages && Object.hasOwn(messages, key) && messages[key];
    if (typeof override === "string" && override.trim()) return override;
    return table && Object.hasOwn(table, key) ? table[key] : key;
  };
}
