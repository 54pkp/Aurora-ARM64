import * as React from "react";
import {DialogButton, Focusable} from "./controls.jsx";
import {focus, takeFocus, GamepadButton} from "./focus.js";

export function Tabs({tabs = [], activeTab, onShowTab, autoFocusContents = false}) {
  const [local, setLocal] = React.useState(null);
  const first = tabs.find(tab => !tab.disabled);
  const active = tabs.find(tab => !tab.disabled && tab.id === (activeTab ?? local)) ?? first;
  const panel = React.useRef(null);
  const bar = React.useRef(null);
  const previous = React.useRef(null);
  const index = tabs.indexOf(active);
  React.useLayoutEffect(() => {
    if (!active || previous.current === active.id) return;
    if (autoFocusContents && panel.current) takeFocus(panel.current);
    else if (previous.current != null) focus(bar.current?.querySelector('[aria-selected="true"]'));
    previous.current = active.id;
  }, [active?.id, autoFocusContents]);
  if (!active) return null;
  function show(tab) {
    if (tab === active) return takeFocus(panel.current);
    setLocal(tab.id);
    onShowTab?.(tab.id);
  }
  function step(offset) {
    for (let i = 1; i < tabs.length; i++) {
      const tab = tabs[(index + i * offset + tabs.length) % tabs.length];
      if (!tab.disabled) {
        show(tab);
        break;
      }
    }
    return true;
  }
  return <Focusable className="dfl-tabs" onButtonDown={event => {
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
    <div key={active.id} ref={panel} role="tabpanel" className="dfl-tab-content" tabIndex={-1}>
      {active.content}
    </div>
  </Focusable>;
}

// A horizontal tab strip leaves enough space for page content in the narrow panel.
export function sidebarFor(router) {
  return function SidebarNavigation({title, showTitle, pages = []}) {
    const path = router.currentPath ?? router.WindowStore?.GamepadUIMainWindowInstance?.m_history?.location?.pathname;
    const [route, setRoute] = React.useState(path);
    React.useEffect(() => setRoute(path), [path]);
    return <>
      {showTitle && <div className="dfl-header">{title}</div>}
      <Tabs activeTab={route} onShowTab={setRoute}
        tabs={pages.map((page, i) => ({...page, id: page.route ?? page.id ?? i}))}/>
    </>;
  };
}
