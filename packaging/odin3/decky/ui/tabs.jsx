import * as React from "react";
import {DialogButton, Focusable} from "./controls.jsx";
import {focus, focusOutside, scheduleFocus, takeFocus, GamepadButton} from "./focus.js";

export function Tabs({tabs = [], activeTab, onShowTab, autoFocusContents = false}) {
  const first = tabs.find(tab => !tab.disabled);
  const [local, setLocal] = React.useState(first?.id);
  const active = tabs.find(tab => !tab.disabled && tab.id === (activeTab ?? local)) ?? first;
  const panel = React.useRef(null);
  const bar = React.useRef(null);
  const previous = React.useRef(null);
  const requested = React.useRef(null);
  const selectedButton = () => bar.current?.querySelector('[aria-selected="true"]');
  React.useLayoutEffect(() => {
    if (activeTab == null && active && local !== active.id) setLocal(active.id);
    const last = previous.current;
    previous.current = active?.id;
    requested.current = null;
    if (!active || last === active.id || focusOutside(bar.current?.parentElement)) return;
    if (autoFocusContents) takeFocus(panel.current);
    else if (last != null) focus(selectedButton());
  }, [active?.id, activeTab, autoFocusContents, local]);
  React.useLayoutEffect(() => {
    // Plain HTML controls do not run Pad's focus recovery when they arrive.
    if (panel.current?.hasAttribute("data-decky-focus")) scheduleFocus();
  }, [active?.content]);
  if (!active) return null;
  function show(tab, stepping = false) {
    if (tab === active && !stepping) {
      requested.current = null;
      return takeFocus(panel.current);
    }
    if (activeTab == null) setLocal(tab.id);
    else {
      // Keep A on the selected tab until the owner commits the new page.
      // Consecutive shoulder presses advance from the latest request.
      focus(selectedButton());
      requested.current = tab.id;
    }
    if (onShowTab?.(tab.id) === false) requested.current = null;
  }
  function step(offset) {
    const pending = tabs.findIndex(tab => !tab.disabled && tab.id === requested.current);
    const index = pending < 0 ? tabs.indexOf(active) : pending;
    for (let i = 1; i < tabs.length; i++) {
      const tab = tabs[(index + i * offset + tabs.length) % tabs.length];
      if (!tab.disabled) {
        show(tab, true);
        break;
      }
    }
    return true;
  }
  return <Focusable className="dfl-tabs" onGamepadBlur={() => { requested.current = null; }} onButtonDown={event => {
    if (event.detail.button === GamepadButton.BUMPER_LEFT) return step(-1);
    if (event.detail.button === GamepadButton.BUMPER_RIGHT) return step(1);
  }}>
    <Focusable ref={bar} className="dfl-tab-row" role="tablist" onMoveLeft={() => step(-1)}
      onMoveRight={() => step(1)} onMoveDown={() => takeFocus(panel.current)}>
      {tabs.map(tab => <DialogButton key={tab.id} role="tab" aria-selected={tab === active}
        focusable={tab === active} disabled={tab.disabled} onClick={() => show(tab)}>
        {tab.title}
      </DialogButton>)}
    </Focusable>
    <div key={active.id} ref={panel} role="tabpanel" className="dfl-tab-content" tabIndex={-1} data-decky-group>
      {active.content}
    </div>
  </Focusable>;
}

// A horizontal tab strip leaves enough space for page content in the narrow panel.
export function sidebarFor(router) {
  return function SidebarNavigation({title, showTitle, pages = []}) {
    const readPath = () =>
      router?.currentPath ?? router?.WindowStore?.GamepadUIMainWindowInstance?.m_history?.location?.pathname;
    const path = readPath();
    const [route, setRoute] = React.useState(path);
    React.useEffect(() => setRoute(path), [path]);
    const visiblePages = (Array.isArray(pages) ? pages : [])
      .filter(p => p && p !== "separator" && typeof p === "object" && p.visible !== false);
    function handleShowTab(nextRoute) {
      setRoute(nextRoute);
      const currentPath = readPath();
      if (typeof nextRoute === "string" && nextRoute.startsWith("/") && nextRoute !== currentPath) {
        router?.Navigate?.(nextRoute);
      }
    }
    return <>
      {showTitle && <div className="dfl-header">{title}</div>}
      <Tabs activeTab={route} onShowTab={handleShowTab}
        tabs={visiblePages.map((page, i) => ({...page, id: page.route ?? page.id ?? i}))}/>
    </>;
  };
}
