import {test} from "node:test";
import assert from "node:assert/strict";
import {interfaceLanguage, translator} from "./locale.js";
import catalog from "./translations.json" with {type: "json"};

test("all host captions have four translations and an English fallback", () => {
  const keys = Object.keys(catalog["zh-CN"]).sort();
  assert.deepEqual(Object.keys(catalog).sort(), ["es", "fr", "ru", "zh-CN"]);
  for (const [locale, table] of Object.entries(catalog)) {
    assert.deepEqual(Object.keys(table).sort(), keys);
    for (const key of keys) {
      assert.ok(table[key].trim());
      assert.equal(translator(locale)(key), table[key]);
      assert.equal(translator(undefined)(key), key);
    }
  }
});

test("interface language accepts Steam and regional names without accepting inherited overrides", () => {
  assert.equal(interfaceLanguage(" FR_ca "), "french");
  assert.equal(interfaceLanguage("zh_Hans_CN"), "schinese");
  assert.equal(interfaceLanguage("zh-Hant-TW"), "tchinese");
  assert.equal(translator("latam")("Cancel"), "Cancelar");
  assert.equal(translator("ru_RU", Object.create({Cancel: "stale"}))("Cancel"), "Отмена");
  assert.equal(translator("schinese", {Cancel: "返回"})("Cancel"), "返回");
  assert.equal(translator("unknown")("Cancel"), "Cancel");
});

test("sc_schinese and sc-schinese normalize to schinese and resolve zh-CN translations", () => {
  for (const input of ["sc_schinese", "sc-schinese", " SC_SCHINESE "]) {
    assert.equal(interfaceLanguage(input), "schinese");
    assert.equal(translator(input)("Cancel"), catalog["zh-CN"]["Cancel"]);
    assert.equal(translator(input)("Action failed"), catalog["zh-CN"]["Action failed"]);
  }
  assert.equal(interfaceLanguage("sc-IT"), "sc-it");
  assert.equal(translator("sc-IT")("Cancel"), "Cancel");
});
