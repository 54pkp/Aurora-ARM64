import {useSyncExternalStore} from "react";

import {interfaceLanguage, translator} from "./locale.js";

let language, messages, notify, invalidate;
let translate = translator();
export let readOnly = false;
export let visible = true;
const subscribers = new Set();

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
  if (next === language && overrides === messages) return;
  language = next;
  messages = overrides;
  translate = translator(language, messages);
  for (const fn of subscribers) fn();
  dirty();
}
export function useText() {
  return useSyncExternalStore(subscribe, () => translate);
}
export const text = key => translate(key);
export const toast = key => notify?.({title: text(key)});
export function dirty() {
  invalidate?.();
  const signal = globalThis.__auroraDirty;
  if (typeof signal === "function" && signal !== invalidate) signal();
}
export const classes = (...args) => args.filter(Boolean).join(" ");

function subscribe(listener) {
  subscribers.add(listener);
  return () => subscribers.delete(listener);
}
export function useQuickAccessVisible() {
  return useSyncExternalStore(subscribe, () => visible);
}
export function updateVisibility(value) {
  if (visible === value) return;
  visible = value;
  for (const fn of subscribers) fn();
  dirty();
}
