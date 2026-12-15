import * as React from "react";
import {createPortal} from "react-dom";
import {createRoot} from "react-dom/client";
import {classes, readOnly, text, toast, visible} from "./runtime.js";
import {enterLayer, focus} from "./focus.js";
import {DialogButton, Field, Focusable, domProps} from "./controls.jsx";

const Dialog = React.createContext(null);

function Layer({close, children}) {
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
  return <Dialog.Provider value={{close, options}}>
    <div className="dfl-layer" ref={node} tabIndex={-1} role="dialog" aria-modal="true"
      onClick={event => {
        event.stopPropagation();
        if (event.target === event.currentTarget) cancel(true);
      }}>
      <div className="dfl-card">{children}</div>
    </div>
  </Dialog.Provider>;
}

class PopupBoundary extends React.Component {
  state = {failed: false};
  static getDerivedStateFromError() { return {failed: true}; }
  render() {
    return this.state.failed ? <div role="alert">
      {text("Unable to open this view")}
      <DialogButton onClick={this.props.close}>{text("Cancel")}</DialogButton>
    </div> : this.props.children;
  }
}

// Host-rendered plugin content is immutable. Imperative Decky popups own a
// separate root and release it exactly once, including when closed from a hook.
export function showModal(view, parent, options = {}) {
  if (!visible || readOnly || !React.isValidElement(view)) return;
  const node = document.createElement("div");
  document.body.appendChild(node);
  const root = createRoot(node);
  let closed = false;
  function close() {
    if (closed) return;
    closed = true;
    // Prevent a second key/pointer event from selecting the same item while
    // React is still finishing the first click and the root awaits unmount.
    node.inert = true;
    queueMicrotask(() => {
      try { root.unmount(); }
      finally { node.remove(); options?.fnOnClose?.(); }
    });
  }
  const content = typeof view.type === "string" || view.type === React.Fragment ?
    view : React.cloneElement(view, {closeModal: close});
  root.render(<Layer close={close}><PopupBoundary close={close}>{content}</PopupBoundary></Layer>);
  return {Close: close};
}
export function showContextMenu(menu) {
  return showModal(menu);
}

export function ModalRoot({children, className, modalClassName, onCancel, bCancelDisabled,
  bDisableBackgroundDismiss, closeModal, onOK, bOKDisabled, ...props}) {
  const dialog = React.useContext(Dialog);
  React.useLayoutEffect(() => {
    if (!dialog) return;
    dialog.options.current = {onCancel, bCancelDisabled, bDisableBackgroundDismiss};
    return () => { dialog.options.current = {}; };
  });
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
export const DialogControlsSection = region("dfl-controls");
export const DialogControlsSectionHeader = region("dfl-section-title");
export const DialogHeader = region("dfl-header");
export const DialogFooter = region("dfl-footer");

export function ConfirmModal({strTitle, strDescription, strOKButtonText, strCancelButtonText,
  bDestructiveWarning, bOKDisabled, bCancelDisabled, onOK, onCancel, closeModal, children, ...props}) {
  const dialog = React.useContext(Dialog);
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
  return <ModalRoot {...props} onCancel={cancel} bCancelDisabled={bCancelDisabled || pending}>
    <DialogHeader>{strTitle}</DialogHeader>
    <DialogBody>{strDescription && <div className="dfl-message">{strDescription}</div>}{children}</DialogBody>
    <DialogFooter>
      <DialogButton className={bDestructiveWarning ? "dfl-danger" : "dfl-primary"}
        disabled={bOKDisabled || pending} onClick={() => finish(onOK)}>
        {strOKButtonText ?? text("OK")}
      </DialogButton>
      <DialogButton disabled={bCancelDisabled || pending} preferredFocus={bDestructiveWarning} onClick={cancel}>
        {strCancelButtonText ?? text("Cancel")}
      </DialogButton>
    </DialogFooter>
  </ModalRoot>;
}

export function Menu({label, cancelText, children}) {
  const dialog = React.useContext(Dialog);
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
      dialog?.close();
      (onClick ?? onSelected)?.(event);
    }}>{children}</DialogButton>;
}

export function Dropdown({rgOptions = [], selectedOption, strDefaultLabel, onChange, onMenuWillOpen,
  onMenuClosed, renderButtonValue, disabled, label, ...props}) {
  const [open, setOpen] = React.useState(false);
  const [waiting, setWaiting] = React.useState(false);
  const selected = rgOptions.find(option => option === selectedOption || Object.is(option.data, selectedOption));
  const value = selected?.label ?? strDefaultLabel ?? text("Select");
  const current = React.useRef(null);
  const loading = React.useRef(0);
  React.useLayoutEffect(() => {
    if (open && current.current) focus(current.current);
  }, [open, waiting, rgOptions.length]);
  function close() {
    loading.current++;
    setOpen(false);
    setWaiting(false);
    onMenuClosed?.();
  }
  React.useLayoutEffect(() => {
    if (disabled && open) close();
  }, [disabled, open]);
  async function show() {
    const request = ++loading.current;
    setOpen(true);
    if (!onMenuWillOpen) return;
    setWaiting(true);
    try { await onMenuWillOpen(); }
    catch { toast("Unable to open this view"); }
    finally { if (request === loading.current) setWaiting(false); }
  }
  const first = rgOptions.find(item => !item.disabled);
  return <>
    <DialogButton {...props} className={classes("dfl-dropdown", props.className)}
      aria-haspopup="menu" aria-expanded={open} disabled={disabled} onClick={show}>
      <span>{renderButtonValue ? renderButtonValue(value) : value}</span><span aria-hidden="true">▾</span>
    </DialogButton>
    {open && !disabled && createPortal(<Layer close={close}>
      <Menu label={label}>
        {!rgOptions.length && <div className="dfl-message">{text(waiting ? "Loading" : "No options")}</div>}
        {rgOptions.map((item, i) => {
          const preferred = item === (selected && !selected.disabled ? selected : first);
          return <MenuItem key={i} role="menuitemradio" aria-checked={item === selected}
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
