import {useSyncExternalStore} from "react";

import {interfaceLanguage, translator} from "./locale.js";

let language, messages, notify, invalidate;
let translate = translator();
export let readOnly = false;
export let visible = true;
const localeSubscribers = new Set();
const visibilitySubscribers = new Set();

function sameMessages(a, b) {
  if (Object.is(a, b)) return true;
  if (!a || !b || typeof a !== "object" || typeof b !== "object") return false;
  const keysA = Object.keys(a);
  const keysB = Object.keys(b);
  if (keysA.length !== keysB.length) return false;
  for (let i = 0; i < keysA.length; i++) {
    const key = keysA[i];
    if (!Object.hasOwn(b, key) || !Object.is(a[key], b[key])) return false;
  }
  return true;
}

export function configure({context = {}, toasts, changed}) {
  language = interfaceLanguage(context.language);
  messages = context.messages;
  translate = translator(language, messages);
  readOnly = !!(context.readOnly ?? context.read_only);
  visible = context.visible !== false;
  notify = toasts;
  invalidate = changed;
}
// Independent popup roots subscribe too. Never remount a plugin to refresh a caption.
export function updateLocale(data) {
  const next = Object.hasOwn(data, "language") ? interfaceLanguage(data.language) : language;
  const overrides = Object.hasOwn(data, "messages") ? data.messages : next === language ? messages : undefined;
  if (next === language && sameMessages(messages, overrides)) return;
  language = next;
  messages = overrides;
  translate = translator(language, messages);
  for (const fn of localeSubscribers) fn();
  dirty();
}
function subscribeLocale(listener) {
  localeSubscribers.add(listener);
  return () => localeSubscribers.delete(listener);
}
function getTranslate() {
  return translate;
}
export function useText() {
  return useSyncExternalStore(subscribeLocale, getTranslate);
}
export const text = key => translate(key);
export const toast = key => notify?.({title: text(key)});
export function dirty() {
  invalidate?.();
  const signal = globalThis.__auroraDirty;
  if (typeof signal === "function" && signal !== invalidate) signal();
}
export const classes = (...args) => args.filter(Boolean).join(" ");

function subscribeVisibility(listener) {
  visibilitySubscribers.add(listener);
  return () => visibilitySubscribers.delete(listener);
}
function getVisible() {
  return visible;
}
export function useQuickAccessVisible() {
  return useSyncExternalStore(subscribeVisibility, getVisible);
}
export function updateVisibility(value) {
  if (visible === value) return;
  visible = value;
  for (const fn of visibilitySubscribers) fn();
  dirty();
}
