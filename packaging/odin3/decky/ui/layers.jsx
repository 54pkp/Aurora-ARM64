import * as React from "react";
import {createPortal} from "react-dom";
import {createRoot} from "react-dom/client";
import {classes, readOnly, useText, toast, visible} from "./runtime.js";
import {enterLayer, focus} from "./focus.js";
import {DialogButton, Field, Focusable, domProps} from "./controls.jsx";

const Dialog = React.createContext(null);

function Layer({close, select, children}) {
  const node = React.useRef(null);
  const options = React.useRef({});
  function cancel(background) {
    if (node.current?.closest("[inert]")) return;
    const {onCancel, bCancelDisabled, bDisableBackgroundDismiss} = options.current;
    if (bCancelDisabled || (background && bDisableBackgroundDismiss)) return;
    // A plugin-owned cancel handler may have to finish cleanup before calling closeModal.
    if (onCancel) onCancel();
    else dismiss.current();
  }
  const dismiss = React.useRef(close);
  dismiss.current = close;
  React.useLayoutEffect(() => enterLayer(node.current, () => cancel(false), () => dismiss.current()), []);
  return <Dialog.Provider value={{close, select, options}}>
    <div className="dfl-layer" ref={node} tabIndex={-1} role="dialog" aria-modal="true"
      onClick={event => {
        event.stopPropagation();
        if (event.target === event.currentTarget) cancel(true);
      }}>
      <div className="dfl-card">{children}</div>
    </div>
  </Dialog.Provider>;
}

function PopupError({close}) {
  const text = useText();
  return <div role="alert">
    {text("Unable to open this view")}
    <DialogButton onClick={close}>{text("Cancel")}</DialogButton>
  </div>;
}

class PopupBoundary extends React.Component {
  state = {failed: false};
  static getDerivedStateFromError() { return {failed: true}; }
  render() {
    return this.state.failed ? <PopupError close={this.props.close}/> : this.props.children;
  }
}

// Host-rendered plugin content is immutable. Imperative Decky popups own a
// separate root and release it exactly once, including when closed from a hook.
let menuRevision = 0;
function showPopup(view, options, menu) {
  if (!visible || readOnly || !React.isValidElement(view)) return {Close: () => false, Update: () => {}};
  const node = document.createElement("div");
  document.body.appendChild(node);
  const root = createRoot(node);
  let closed = false;
  function close() {
    if (closed) return false;
    closed = true;
    // Prevent a second key/pointer event from selecting the same item while
    // React is still finishing the first click and the root awaits unmount.
    node.inert = true;
    queueMicrotask(() => {
      try { root.unmount(); }
      finally { node.remove(); options?.fnOnClose?.(); }
    });
  }
  // A menu opened synchronously by an item is its child. Keep the parent
  // mounted so B returns to that item. Ordinary selections close once.
  if (menu) menuRevision++;
  let choosing = false;
  function select(action) {
    if (closed || choosing || node.closest("[inert]")) return;
    const before = menuRevision;
    choosing = true;
    try { action(); }
    finally {
      choosing = false;
      if (before === menuRevision) close();
    }
  }
  function renderView(targetView) {
    const content = typeof targetView.type === "string" || targetView.type === React.Fragment ?
      targetView : React.cloneElement(targetView, {closeModal: targetView.props?.closeModal ?? close});
    root.render(<Layer close={close} select={menu ? select : undefined}>
      <PopupBoundary close={close}>{content}</PopupBoundary>
    </Layer>);
  }
  function update(nextView) {
    if (closed || !React.isValidElement(nextView)) return;
    renderView(nextView);
  }
  renderView(view);
  return {Close: close, Update: update};
}
export function showModal(view, parent, options = {}) {
  return showPopup(view, options, view?.type === Menu);
}
export function showContextMenu(menu) {
  return showPopup(menu, undefined, true);
}

export function ModalRoot({children, className, modalClassName, onCancel, bCancelDisabled,
  bDisableBackgroundDismiss, closeModal, onOK, bOKDisabled, ...props}) {
  const dialog = React.useContext(Dialog);
  const cancelHandler = onCancel ?? closeModal;
  React.useLayoutEffect(() => {
    if (!dialog) return;
    dialog.options.current = {onCancel: cancelHandler, bCancelDisabled, bDisableBackgroundDismiss};
    return () => { dialog.options.current = {}; };
  }, [dialog, cancelHandler, bCancelDisabled, bDisableBackgroundDismiss]);
  return <div className={classes("Panel", modalClassName)}>
    <Focusable {...domProps(props)} className={classes("dfl-modal", className)} focusableIfEmpty={!!onOK}
      onOKButton={event => {
        if (!onOK || event.target !== event.currentTarget) return false;
        if (!bOKDisabled) onOK();
        return true;
      }} tabIndex={-1}>
      {children}
    </Focusable>
  </div>;
}
function region(base) {
  return function Region({children, className, ...props}) {
    return <div {...domProps(props)} className={classes(base, className)}>{children}</div>;
  };
}
export const DialogBody = region("dfl-body");
export const DialogBodyText = region("dfl-body-text");
export const DialogControlsSection = region("dfl-controls");
export const DialogControlsSectionHeader = region("dfl-section-title");
export const DialogHeader = region("dfl-header");
export const DialogSubHeader = region("dfl-subheader");
export const DialogLabel = region("dfl-label");
export const DialogFooter = region("dfl-footer");
export const ModalPosition = region("dfl-modal-position");

export function SimpleModal({active = true, children, className, ...props}) {
  if (active === false) return null;
  return <ModalRoot {...props} className={classes("dfl-simple-modal", className)}>{children}</ModalRoot>;
}

export function ConfirmModal({strTitle, strDescription, strOKButtonText, strCancelButtonText,
  bDestructiveWarning, bAlertDialog, bOKDisabled, bCancelDisabled, onOK, onCancel, closeModal, children, ...props}) {
  const dialog = React.useContext(Dialog);
  const text = useText();
  const [pending, setPending] = React.useState(false);
  const busy = React.useRef(false);
  async function finish(callback) {
    if (busy.current) return;
    busy.current = true;
    setPending(true);
    try {
      if (await callback?.() !== false) (closeModal ?? dialog?.close)?.();
    } catch {
      toast("Action failed");
    } finally {
      busy.current = false;
      setPending(false);
    }
  }
  const cancel = () => finish(onCancel);
  return <ModalRoot {...props} closeModal={closeModal} onCancel={cancel} bCancelDisabled={bCancelDisabled || pending}>
    <DialogHeader>{strTitle}</DialogHeader>
    <DialogBody aria-disabled={pending || undefined}>{strDescription && <div className="dfl-message">{strDescription}</div>}{children}</DialogBody>
    <DialogFooter>
      <DialogButton className={bDestructiveWarning ? "dfl-danger" : "dfl-primary"}
        disabled={bOKDisabled || pending} onClick={() => finish(onOK)}>
        {strOKButtonText ?? text("OK")}
      </DialogButton>
      {!bAlertDialog && <DialogButton disabled={bCancelDisabled || pending} preferredFocus={bDestructiveWarning} onClick={cancel}>
        {strCancelButtonText ?? text("Cancel")}
      </DialogButton>}
    </DialogFooter>
  </ModalRoot>;
}

export function Menu({label, cancelText, children}) {
  const dialog = React.useContext(Dialog);
  const text = useText();
  return <div className="dfl-menu">
    {label && <DialogHeader>{label}</DialogHeader>}
    <div role="menu">{children}</div>
    <DialogButton className="dfl-cancel" onClick={dialog?.close}>{cancelText ?? text("Cancel")}</DialogButton>
  </div>;
}
export function MenuItem({onSelected, onClick, tone, className, children, ...props}) {
  const dialog = React.useContext(Dialog);
  return <DialogButton role="menuitem" {...props}
    className={classes("dfl-menu-item", tone === "destructive" && "dfl-danger", className)}
    onClick={event => {
      event.stopPropagation();
      const action = () => (onClick ?? onSelected)?.(event);
      if (dialog?.select) return dialog.select(action);
      if (dialog?.close() !== false) action();
    }}>{children}</DialogButton>;
}
export function MenuGroup({label, children, className, ...props}) {
  return <div role="group" aria-label={typeof label === "string" ? label : undefined} {...domProps(props)}
    className={classes("dfl-menu-group", className)}>
    {label != null && <div className="dfl-section-title">{label}</div>}
    {children}
  </div>;
}
export function MenuSeparator({className, ...props}) {
  return <hr role="separator" {...domProps(props)} className={classes("dfl-menu-separator", className)}/>;
}

export function Dropdown({rgOptions = [], selectedOption, strDefaultLabel, onChange, onMenuWillOpen,
  onMenuClosed, renderButtonValue, disabled, label, ...props}) {
  const text = useText();
  const [open, setOpen] = React.useState(false);
  const [status, setStatus] = React.useState("No options");
  const options = Array.isArray(rgOptions) ? rgOptions.filter(item => item != null) : [];
  const blocked = disabled || !!props.hidden || [props["aria-disabled"], props["aria-hidden"]]
    .some(flag => flag === true || flag === "true");
  const counts = new Map();
  for (const {data} of options) counts.set(data, (counts.get(data) ?? 0) + 1);
  const byData = data => data === undefined ? undefined : options.find(item => Object.is(item.data, data));
  // Prefer exact identities. An owner may keep the object returned by
  // onChange even when a refresh recreates all the option objects.
  let selected = options.find(item => item === selectedOption) ?? byData(selectedOption);
  if (!selected && selectedOption && typeof selectedOption === "object" &&
    Object.hasOwn(selectedOption, "label") && counts.get(selectedOption.data) === 1) {
    selected = byData(selectedOption.data);
  }
  const value = selected?.label ?? strDefaultLabel ?? text("Select");
  const current = React.useRef(null);
  const session = React.useRef(null);
  const first = options.find(item => !item.disabled);
  const available = open && !!first;
  // Opening a formerly empty list should focus an option. Refreshing an
  // existing list must not override a manual choice, including Cancel.
  React.useLayoutEffect(() => {
    const request = session.current;
    if (available && request && !request.focused && current.current) {
      request.focused = true;
      focus(current.current);
    }
  }, [available]);
  React.useLayoutEffect(() => () => { session.current = null; }, []);
  function close() {
    if (!session.current) return false;
    session.current = null;
    setOpen(false);
    setStatus("No options");
    onMenuClosed?.();
  }
  React.useLayoutEffect(() => {
    if (blocked && open) close();
  }, [blocked, open]);
  async function show() {
    if (blocked || open || session.current) return;
    const request = {};
    session.current = request;
    setOpen(true);
    if (!onMenuWillOpen) return;
    setStatus("Loading");
    try { await onMenuWillOpen(); }
    catch {
      if (request === session.current) {
        setStatus("Unable to load options");
        toast("Unable to load options");
      }
      return;
    }
    if (request === session.current) setStatus("No options");
  }
  // Reuse the DOM node for the same option, even during a pointer gesture.
  // Object-valued data is matched by reference without serializing it.
  const keys = React.useRef(new WeakMap());
  const nextKey = React.useRef(0);
  const occurrences = new Map();
  function optionKey(item) {
    // Equal data does not make two different choices interchangeable.
    const value = item.data === undefined || counts.get(item.data) > 1 ? item : item.data;
    let id;
    if (value !== null && (typeof value === "object" || typeof value === "function")) {
      if (!keys.current.has(value)) keys.current.set(value, ++nextKey.current);
      id = "ref:" + keys.current.get(value);
    } else id = typeof value + ":" + String(value);
    const count = occurrences.get(id) ?? 0;
    occurrences.set(id, count + 1);
    return count + ":" + id;
  }
  const labelText = typeof label === "string" ? label.trim() : "";
  const valueText = typeof value === "string" ? value.trim() : "";
  const ariaLabel = props["aria-label"] ?? (
    labelText
      ? (valueText && valueText !== labelText ? `${labelText} · ${valueText}` : labelText)
      : undefined
  );
  return <>
    <DialogButton {...props} aria-label={ariaLabel} className={classes("dfl-dropdown", props.className)}
      aria-haspopup="menu" aria-expanded={open} disabled={disabled} onClick={show}>
      <span>{renderButtonValue ? renderButtonValue(value) : value}</span><span aria-hidden="true">▾</span>
    </DialogButton>
    {open && !blocked && createPortal(<Layer close={close}>
      <Menu label={label}>
        {!options.length && <div className="dfl-message">{text(status)}</div>}
        {options.map(item => {
          const preferred = item === (selected && !selected.disabled ? selected : first);
          return <MenuItem key={optionKey(item)} role="menuitemradio" aria-checked={item === selected}
            preferredFocus={preferred} ref={preferred ? current : undefined} disabled={item.disabled}
            onSelected={() => onChange?.(item)}>
            {item.label}{item === selected && <span aria-hidden="true"> ✓</span>}
          </MenuItem>;
        })}
      </Menu>
    </Layer>, document.body)}
  </>;
}
export function DropdownItem({label, description, layout, bottomSeparator, ...props}) {
  return <Field {...{label, description, layout, bottomSeparator}} disabled={props.disabled}>
    <Dropdown {...props} label={label}/>
  </Field>;
}
