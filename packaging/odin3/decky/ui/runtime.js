import {useSyncExternalStore} from "react";

const captions = {
  "Clear": ["清除","Borrar","Effacer","Очистить"],
  "Action failed": ["操作失败","Error en la operación","Échec de l’action","Не удалось выполнить действие"],
  "OK": ["确定","Aceptar","Valider","ОК"],
  "Cancel": ["取消","Cancelar","Annuler","Отмена"],
  "Select": ["请选择","Seleccionar","Sélectionner","Выбрать"],
  "No options": ["暂无选项","Sin opciones","Aucune option","Нет вариантов"],
  "Unable to open this view": ["无法打开此界面","No se puede abrir esta vista","Impossible d’ouvrir cette vue","Не удалось открыть этот экран"],
  "External links are unavailable": ["暂不支持打开外部链接","Enlaces externos no disponibles","Liens externes indisponibles","Внешние ссылки недоступны"],
  "Password entry unavailable": ["暂不支持输入密码","No se pueden introducir contraseñas","Saisie de mot de passe indisponible","Ввод пароля недоступен"],
  "Keyboard unavailable": ["键盘不可用","Teclado no disponible","Clavier indisponible","Клавиатура недоступна"],
  "Loading": ["加载中","Cargando","Chargement","Загрузка"],
};
const languageIndex = {
  schinese: 0, "zh-cn": 0, "zh-hans": 0, zh: 0,
  spanish: 1, latam: 1, es: 1, french: 2, fr: 2, russian: 3, ru: 3,
};
let language, messages, notify, invalidate;
export let readOnly = false;
export let visible = true;
const subscribers = new Set();

export function configure({context = {}, toasts, changed}) {
  const key = String(context.language ?? "").toLowerCase();
  language = languageIndex[key] ?? languageIndex[key.split("-")[0]];
  messages = context.messages;
  readOnly = !!(context.readOnly ?? context.read_only);
  visible = context.visible !== false;
  notify = toasts;
  invalidate = changed;
}
export const text = key => messages?.[key] ?? captions[key]?.[language] ?? key;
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
