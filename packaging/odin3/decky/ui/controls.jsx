import * as React from "react";
import {classes, readOnly, useText} from "./runtime.js";
import {clearInput, focusWithin, padEvent, requestKeyboard, scheduleFocus, takeFocus} from "./focus.js";

const directions = {up: "onMoveUp", down: "onMoveDown", left: "onMoveLeft", right: "onMoveRight"};
const actions = {accept: "onOKButton", back: "onCancelButton", x: "onSecondaryButton", y: "onOptionsButton"};
function childAction(event) {
  const action = event.target.closest("button,input,textarea,select,a[href],[data-decky-action]");
  return action && action !== event.currentTarget && event.currentTarget.contains(action);
}
function handlePad(props, event) {
  const key = event.detail.key;
  if (key === "accept" && childAction(event)) return;
  const consume = () => { event.preventDefault(); event.stopPropagation(); };
  if (props.onButtonDown?.(event) === true || event.defaultPrevented || event.cancelBubble) return consume();
  if (directions[key]) {
    if (props.onGamepadDirection?.(event) === true || event.defaultPrevented || event.cancelBubble) return consume();
    if (props[directions[key]]?.(event) === true || event.defaultPrevented || event.cancelBubble) consume();
    return;
  }
  const fn = props[actions[key]];
  if (fn && fn(event) !== false) consume();
}

const attributes = new Set([
  "id", "role", "style", "title", "lang", "dir", "hidden", "inert", "name", "draggable",
  "onKeyDown", "onKeyUp", "onMouseDown", "onMouseUp", "onMouseEnter", "onMouseLeave",
  "onPointerDown", "onPointerUp", "onPointerMove", "onPointerCancel", "onContextMenu", "onScroll",
]);
export function domProps(props) {
  const result = {};
  for (const [key, value] of Object.entries(props)) {
    if (attributes.has(key) || /^(aria-|data-)/.test(key)) result[key] = value;
  }
  return result;
}

// Folding a group can hide a still-mounted control without changing any
// of its own props. Recheck focus after the commit, keeping a valid target.
function useFocusRecovery(props, disabled, tabIndex) {
  React.useLayoutEffect(() => {
    scheduleFocus();
    return scheduleFocus;
  }, [disabled, tabIndex, props.focusable, props.hidden, props.inert, props["aria-hidden"], props["aria-disabled"],
    props.style?.display, props.style?.visibility]);
}

function Pad({element: Tag, base, props, children}) {
  const node = React.useRef(null);
  const propsRef = React.useRef(props);
  propsRef.current = props;
  const [focused, setFocused] = React.useState(false);
  const button = Tag === "button";
  const disabled = !!props.disabled || props["aria-disabled"] === true ||
    props["aria-disabled"] === "true" || (button && readOnly);
  const click = props.onClick ?? props.onActivate;
  const interactive = props.focusable ?? !!(click || props.onOKButton);
  const tabIndex = disabled || props.focusable === false ? -1 :
    props.tabIndex ?? (button || interactive ? 0 : props.focusableIfEmpty ? -1 : undefined);
  useFocusRecovery(props, disabled, tabIndex);
  React.useImperativeHandle(props.ref, () => node.current, []);
  React.useImperativeHandle(props.navRef, () => ({
    TakeFocus: () => takeFocus(node.current),
    BFocusWithin: () => focusWithin(node.current),
    get Element() { return node.current; },
  }), []);
  const gained = React.useCallback(event => {
    if (event.target === node.current) setFocused(true);
    if (!node.current?.contains(event.relatedTarget)) propsRef.current.onGamepadFocus?.(event);
    propsRef.current.fnScrollIntoViewHandler?.({Element: event.target});
  }, []);
  const lost = React.useCallback(event => {
    if (event.target === node.current) setFocused(false);
    if (!node.current?.contains(event.relatedTarget)) propsRef.current.onGamepadBlur?.(event);
  }, []);
  React.useLayoutEffect(() => {
    const target = node.current;
    if (!target) return;
    const listener = event => handlePad(propsRef.current, event);
    target.addEventListener(padEvent, listener);
    target.addEventListener("aurora-focus", gained);
    target.addEventListener("aurora-blur", lost);
    return () => {
      target.removeEventListener(padEvent, listener);
      target.removeEventListener("aurora-focus", gained);
      target.removeEventListener("aurora-blur", lost);
    };
  }, [Tag, gained, lost]);
  const handleFocus = React.useCallback(event => {
    propsRef.current.onFocus?.(event);
    gained(event);
  }, [gained]);
  const handleBlur = React.useCallback(event => {
    propsRef.current.onBlur?.(event);
    lost(event);
  }, [lost]);
  const handleClick = React.useCallback(event => {
    const fn = propsRef.current.onClick ?? propsRef.current.onActivate;
    if (fn && !childAction(event)) fn(event);
  }, []);
  const flow = props["flow-children"] ?? props.flowChildren;
  const grid = flow === "grid" || props.role === "grid" || ["grid", "inline-grid"].includes(props.style?.display);
  return <Tag {...domProps(props)} ref={node} tabIndex={tabIndex}
    type={button ? "button" : undefined} disabled={button && disabled || undefined}
    aria-disabled={disabled || props["aria-disabled"]}
    data-decky-no-pad={props.focusable === false || undefined}
    data-decky-action={!!(click || props.onOKButton) || undefined}
    data-decky-ok={props.onOKButton && !click && tabIndex >= 0 ? true : undefined}
    data-decky-group={!button && !click && !props.onOKButton && tabIndex >= 0 || undefined}
    data-decky-fallback={props.focusableIfEmpty || undefined}
    data-decky-flow={grid ? "grid" : flow} data-decky-preferred={props.preferredFocus || undefined}
    data-decky-no-ring={props.noFocusRing || undefined}
    className={classes(base, props.className, focused && "gpfocus", focused && props.focusClassName)}
    onFocus={handleFocus}
    onBlur={handleBlur}
    onClick={!disabled && !readOnly && click ? handleClick : undefined}>
    {children}
  </Tag>;
}

export function Focusable(props) {
  return <Pad element="div" base="dfl-focus" props={props}>{props.children}</Pad>;
}
// Prune only content we can prove empty without executing plugin components.
// Styled switch/checkbox affordances are visible even when they have no text.
function hasContent(node) {
  if (Array.isArray(node)) return node.some(hasContent);
  if (typeof node === "string") return node.trim().length > 0;
  if (typeof node === "number") return true;
  if (!React.isValidElement(node)) return false;
  const {type, props} = node;
  if (props.hidden || props.style?.display === "none" || props.style?.visibility === "hidden") return false;
  if (type === React.Fragment) return hasContent(props.children);
  if (typeof type !== "string") return true;
  if (type === "img") return typeof props.src === "string" && props.src.trim().length > 0;
  if (type === "path") return typeof props.d === "string" && props.d.trim().length > 0;
  if (type === "title" || type === "desc" || type === "defs") return false;
  if (type === "use") return !!(props.href || props.xlinkHref);
  if (["line", "circle", "rect", "ellipse", "polygon", "polyline", "input", "select", "canvas"].includes(type)) return true;
  if (props.style?.backgroundImage && props.style.backgroundImage !== "none") return true;
  return hasContent(props.children);
}
export function DialogButton(props) {
  const control = props.role === "switch" || props.role === "checkbox";
  const content = hasContent(props.children) || control ? props.children :
    hasContent(props.icon) ? props.icon : props["aria-label"];
  if (!control && !hasContent(content)) return null;
  return <Pad element="button" base="DialogButton dfl-button" props={props}>{content}</Pad>;
}
export function DialogButtonPrimary(props) {
  return <DialogButton {...props} className={classes("dfl-primary", props.className)}/>;
}
export function DialogButtonSecondary(props) {
  return <DialogButton {...props} className={classes("dfl-secondary", props.className)}/>;
}
// Native buttons synthesize one click for Enter/Space. Route gamepad OK to
// the same click path; preventDefault remains a plugin's explicit veto.
function binaryActions(checked, onChange, onClick, onActivate, onOKButton) {
  return {
    onClick(event) {
      (onClick ?? onActivate)?.(event);
      if (!event.defaultPrevented) onChange?.(!checked);
    },
    onOKButton(event) {
      const button = event.currentTarget;
      if (readOnly || button.closest(":disabled,[aria-disabled=true],[inert]")) return true;
      if (onOKButton !== (onClick ?? onActivate)) onOKButton?.(event);
      if (!event.defaultPrevented && button.isConnected && !button.disabled) button.click();
      return true;
    },
  };
}
export function DialogCheckbox({checked, value, onChange, onClick, onActivate, onOKButton,
  label, description, disabled, className, ...props}) {
  const selected = !!(checked ?? value);
  const box = <DialogButton {...props} role="checkbox" aria-checked={selected} disabled={disabled}
    className={classes("dfl-checkbox", className)}
    {...binaryActions(selected, onChange, onClick, onActivate, onOKButton)}>{selected ? "✓" : ""}</DialogButton>;
  return label != null || description != null ?
    <Field {...{label, description, disabled}}>{box}</Field> : box;
}
export function ScrollPanel({children, className, ...props}) {
  return <Focusable {...props} className={classes("dfl-scroll-panel", className)}>{children}</Focusable>;
}
export function ControlsList({children, alignItems, spacing, className, style, ...props}) {
  const gap = spacing === "extra" ? 16 : spacing === "standard" ? 8 : spacing;
  const mergedStyle = React.useMemo(
    () => ((alignItems || gap != null || style)
      ? {...(alignItems ? {alignItems} : null), ...(gap != null ? {gap} : null), ...style}
      : undefined),
    [alignItems, gap, style],
  );
  return <Focusable {...props} className={classes("dfl-controls", className)} style={mergedStyle}>
    {children}
  </Focusable>;
}
export function PanelSection({title, children, className, ...props}) {
  useFocusRecovery(props);
  return <section {...domProps(props)} className={classes("dfl-section", className)}>
    {title != null && <div className="dfl-section-title">{title}</div>}
    {children}
  </section>;
}
export function PanelSectionRow({children, className, ...props}) {
  useFocusRecovery(props);
  return <div {...domProps(props)} className={classes("dfl-row", className)}>{children}</div>;
}

export function Field({label, description, icon, children, childrenLayout, layout, className,
  childrenContainerWidth, bottomSeparator, padding, spacingBetweenLabelAndChild, ref, ...props}) {
  const below = (childrenLayout ?? layout) === "below" || (!label && !description);
  const hints = [["A", props.onOKActionDescription], ["B", props.onCancelActionDescription],
    ["X", props.onSecondaryActionDescription], ["Y", props.onOptionsActionDescription]]
    .filter(([, hint]) => hint);
  if (![label, description, icon, children].some(hasContent)) return null;
  return <Focusable ref={ref} {...props}
    className={classes("dfl-field", below && "dfl-below",
      childrenContainerWidth === "max" && "dfl-full-width", className)}
    data-separator={bottomSeparator} data-padding={padding} data-spacing={spacingBetweenLabelAndChild}
    data-children-width={childrenContainerWidth}>
    {hasContent(icon) && <span className="dfl-icon">{icon}</span>}
    {(label != null || description != null) && <div className="dfl-copy">
      {label != null && <div className="dfl-label">{label}</div>}
      {description != null && <div className="dfl-description">{description}</div>}
      {hints.length > 0 && <div className="dfl-hints">
        {hints.map(([button, hint]) => <span key={button}><b>{button}</b> {hint}</span>)}
      </div>}
    </div>}
    {children != null && <div className="dfl-control" data-width={childrenContainerWidth}>{children}</div>}
  </Focusable>;
}

export function ButtonItem({label, description, bottomSeparator, layout, childrenContainerWidth, ...props}) {
  const content = [props.children, props.icon, props["aria-label"]].find(hasContent);
  // Some plugins put the actionable caption in label rather than children.
  // Move it into the button instead of keeping a blank second focus target.
  if (!hasContent(content) && hasContent(label) && (props.onClick || props.onOKButton || props.onActivate)) {
    return <Field {...{description, bottomSeparator, layout, childrenContainerWidth}} disabled={props.disabled}>
      <DialogButton {...props}>{label}</DialogButton>
    </Field>;
  }
  const labelText = typeof label === "string" ? label.trim() : "";
  const contentText = typeof content === "string" ? content.trim() : "";
  const ariaLabel = props["aria-label"] ?? (
    labelText
      ? (contentText && contentText !== labelText ? `${labelText} · ${contentText}` : labelText)
      : undefined
  );
  return <Field {...{label, description, bottomSeparator, layout, childrenContainerWidth}} disabled={props.disabled}>
    {hasContent(content) && <DialogButton {...props} aria-label={ariaLabel}>{content}</DialogButton>}
  </Field>;
}

export function Toggle({checked, value, onChange, onClick, onActivate, onOKButton, className, ...props}) {
  const selected = !!(checked ?? value);
  return <DialogButton {...props} role="switch" aria-checked={selected}
    className={classes("dfl-toggle", className)}
    {...binaryActions(selected, onChange, onClick, onActivate, onOKButton)}><span aria-hidden="true"/></DialogButton>;
}
export function ToggleField({checked, value, onChange, disabled, label, description,
  onClick, onActivate, onOKButton, focusable, ...props}) {
  const control = React.useRef(null);
  const clickControl = React.useCallback(() => control.current?.click(), []);
  const okControl = React.useCallback(() => { if (!readOnly && !disabled) control.current?.click(); }, [disabled]);
  return <Field {...props} {...{label, description, disabled}} focusable={false}
    onClick={clickControl}
    onOKButton={okControl}>
    <Toggle ref={control} checked={!!(checked ?? value)}
      {...{onChange, onClick, onActivate, onOKButton, focusable, disabled}}
      aria-label={typeof label === "string" ? label : props["aria-label"]}/>
  </Field>;
}

export function TextField({value, defaultValue, label, description, type, bIsPassword, mustBeNumeric,
  mustBeURL, rangeMin, rangeMax, multiline, placeholder, disabled, readOnly: locked, className,
  onChange, onBlur, onFocus, onClick, maxLength, ref, bShowClearAction, ...props}) {
  const text = useText();
  const input = React.useRef(null);
  React.useImperativeHandle(ref, () => input.current, [multiline, bIsPassword, type]);
  useFocusRecovery(props, disabled);
  const availability = {
    hidden: props.hidden, inert: props.inert,
    "aria-hidden": props["aria-hidden"], "aria-disabled": props["aria-disabled"],
  };
  const password = bIsPassword || props.isPassword || props.password ||
    [type, props.inputType].some(kind => String(kind).toLowerCase() === "password");
  const protectedInput = !!(password || props.sensitive || props.protected || props.secret);
  const Tag = multiline && !password ? "textarea" : "input";
  const inputType = password ? "password" : type ?? props.inputType ?? (mustBeNumeric ? "number" : mustBeURL ? "url" : "text");
  const field = <Tag {...domProps(props)} ref={input} type={Tag === "input" ? inputType : undefined}
    className={classes("dfl-input", className)} data-decky-secret={protectedInput || undefined}
    aria-label={props["aria-label"] ?? (typeof label === "string" ? label : undefined)}
    disabled={disabled || readOnly} readOnly={locked} placeholder={placeholder} maxLength={maxLength}
    min={rangeMin ?? props.min} max={rangeMax ?? props.max} step={props.step}
    autoComplete={props.autoComplete ?? "off"} spellCheck={false} value={value} defaultValue={defaultValue}
    onChange={onChange} onBlur={onBlur} onFocus={onFocus} onClick={event => {
      onClick?.(event);
      if (!event.defaultPrevented) requestKeyboard(event.currentTarget);
    }}/>;
  const control = bShowClearAction && !protectedInput ? <div {...availability} className="dfl-split">
    {field}
    <DialogButton className="dfl-compact" disabled={disabled || locked || value === ""}
      aria-label={text("Clear")} onClick={() => clearInput(input.current)}>×</DialogButton>
  </div> : field;
  return label != null || description != null ?
    <Field {...availability} {...{label, description, disabled}} layout="below">{control}</Field> : control;
}

export function SliderField({value, min = 0, max = 100, step = 1, disabled, onChange, label, description,
  showValue, valueSuffix, renderValue, notchLabels, notchCount, notchTicksVisible, validValues, ...props}) {
  const locked = disabled || readOnly || props.readOnly || props["aria-disabled"] === true || props["aria-disabled"] === "true";
  useFocusRecovery(props, locked);
  const choices = Array.isArray(validValues) && validValues.length ? validValues : null;
  const position = choices ? Math.max(0, choices.indexOf(value)) : value;
  const formatted = renderValue ? renderValue(value) : <>{value}{valueSuffix}</>;
  const count = Math.min(100, notchCount ?? notchLabels?.length ?? 0);
  return <Field {...props} layout="below" label={showValue ?
    <div className="dfl-split"><span>{label}</span><output>{formatted}</output></div> : label}
    description={description} disabled={disabled}>
    <input className="dfl-slider" type="range" min={choices ? 0 : min} max={choices ? choices.length - 1 : max}
      step={choices ? 1 : step} value={position ?? min} disabled={locked}
      aria-label={typeof label === "string" ? label : props["aria-label"]}
      aria-valuetext={String(value ?? "")}
      onChange={event => onChange?.(choices ? choices[event.target.valueAsNumber] : event.target.valueAsNumber)}/>
    {(notchTicksVisible || notchLabels?.length > 0) && <div className="dfl-notches">
      {Array.from({length: count}, (_, i) => {
        const entry = notchLabels?.find(label => label?.notchIndex === i) ?? notchLabels?.[i];
        return <span key={i}>{notchTicksVisible && <i/>}{entry?.label ?? entry}</span>;
      })}
    </div>}
  </Field>;
}

export function ProgressBar({nProgress, indeterminate, className, ...props}) {
  const value = Math.min(100, Math.max(0, Number(nProgress) || 0));
  const fillStyle = React.useMemo(
    () => ({width: indeterminate ? "100%" : value + "%"}),
    [indeterminate, value],
  );
  return <div {...domProps(props)} className={classes("dfl-progress", className)} role="progressbar"
    aria-valuenow={indeterminate ? undefined : value}>
    <div style={fillStyle} data-indeterminate={indeterminate}/>
  </div>;
}
export function ProgressBarWithInfo({sOperationText, nProgress, indeterminate, ...props}) {
  return <Field {...props} layout="below" label={<div className="dfl-split">{sOperationText}
    {!indeterminate && <output>{Math.round(nProgress || 0)}%</output>}</div>}>
    <ProgressBar {...{nProgress, indeterminate}}/>
  </Field>;
}
export function Spinner({className, ...props}) {
  const text = useText();
  return <span aria-label={text("Loading")} role="status" {...domProps(props)}
    className={classes("dfl-spinner", className)}>⋯</span>;
}
export function SteamSpinner({className, ...props}) {
  return <Spinner {...props} className={classes("dfl-steam-spinner", className)}/>;
}
export function Marquee({children, className, ...props}) {
  return <span {...domProps(props)} className={classes("dfl-marquee", className)}>{children}</span>;
}
export function ReorderableList({entries = [], onSave, interactables: Interactables, fieldProps}) {
  const ordered = React.useMemo(
    () => (Array.isArray(entries) ? [...entries].sort((a, b) => (a?.position ?? 0) - (b?.position ?? 0)) : []),
    [entries],
  );
  function moveItem(index, delta) {
    const nextIndex = index + delta;
    if (nextIndex < 0 || nextIndex >= ordered.length) return;
    const copy = ordered.slice();
    const [item] = copy.splice(index, 1);
    copy.splice(nextIndex, 0, item);
    onSave?.(copy.map((entry, position) => ({...entry, position})));
  }
  return <div className="dfl-reorderable-list" role="list">
    {ordered.map((entry, index) => <div key={entry?.position ?? index} role="listitem" className="dfl-reorderable-item">
      <Field {...fieldProps} label={entry?.label}>
        <div className="dfl-split">
          {Interactables ? <Interactables entry={entry}/> : null}
          <DialogButton className="dfl-compact" disabled={index === 0} aria-label="Move up"
            onClick={() => moveItem(index, -1)}>↑</DialogButton>
          <DialogButton className="dfl-compact" disabled={index === ordered.length - 1} aria-label="Move down"
            onClick={() => moveItem(index, 1)}>↓</DialogButton>
        </div>
      </Field>
    </div>)}
  </div>;
}
