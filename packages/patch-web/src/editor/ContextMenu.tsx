// The canvas's right-click menu: what can be done to the node (or the
// selection) under the pointer, or to the graph when it opens on empty
// canvas. A touch long-press raises the same event, so it works on a tablet.

import { useEffect, useLayoutEffect, useRef, useState } from "react";

export interface MenuItem {
  label: string;
  /** A keyboard shortcut, shown beside the label. */
  hint?: string;
  disabled?: boolean;
  danger?: boolean;
  /** Draw a divider above this item. */
  divider?: boolean;
  run: () => void;
}

export function ContextMenu({
  at,
  title,
  items,
  onClose,
}: {
  /** Where it opened, in pixels from the canvas's top-left corner. */
  at: { x: number; y: number };
  title: string;
  items: MenuItem[];
  onClose: () => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState(at);
  // Keep the whole menu on the canvas: flip it back from the right and
  // bottom edges once its size is known.
  useLayoutEffect(() => {
    const el = ref.current;
    const box = el?.offsetParent;
    if (!el || !box) return;
    setPos({
      x: Math.max(4, Math.min(at.x, box.clientWidth - el.offsetWidth - 4)),
      y: Math.max(4, Math.min(at.y, box.clientHeight - el.offsetHeight - 4)),
    });
  }, [at.x, at.y, items.length]);
  useEffect(() => {
    ref.current?.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus({ preventScroll: true });
  }, []);
  // A press, a scroll or a resize anywhere else closes it.
  useEffect(() => {
    const away = (e: Event) => {
      if (!ref.current?.contains(e.target as Node)) onClose();
    };
    window.addEventListener("pointerdown", away, true);
    window.addEventListener("wheel", away, true);
    window.addEventListener("resize", onClose);
    window.addEventListener("blur", onClose);
    return () => {
      window.removeEventListener("pointerdown", away, true);
      window.removeEventListener("wheel", away, true);
      window.removeEventListener("resize", onClose);
      window.removeEventListener("blur", onClose);
    };
  }, [onClose]);
  const onKeyDown = (e: React.KeyboardEvent) => {
    // The editor's own shortcuts (Delete, Ctrl+D) stay out of an open menu.
    e.stopPropagation();
    if (e.key === "Escape" || e.key === "Tab") {
      e.preventDefault();
      onClose();
      return;
    }
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp" && e.key !== "Home" && e.key !== "End") return;
    e.preventDefault();
    const buttons = [...(ref.current?.querySelectorAll<HTMLButtonElement>("button:not(:disabled)") ?? [])];
    if (buttons.length === 0) return;
    const i = buttons.indexOf(document.activeElement as HTMLButtonElement);
    const next =
      e.key === "Home"
        ? 0
        : e.key === "End"
          ? buttons.length - 1
          : (i + (e.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length;
    buttons[next].focus();
  };
  return (
    <div
      className="patch-context-menu nodrag nopan nowheel"
      role="menu"
      aria-label={title}
      ref={ref}
      style={{ left: pos.x, top: pos.y }}
      onKeyDown={onKeyDown}
      onContextMenu={(e) => e.preventDefault()}
    >
      <div className="patch-context-title">{title}</div>
      {items.map((item) => (
        <button
          key={item.label}
          type="button"
          role="menuitem"
          className={`${item.danger ? "danger" : ""} ${item.divider ? "divided" : ""}`}
          disabled={item.disabled}
          onClick={() => {
            onClose();
            item.run();
          }}
        >
          <span>{item.label}</span>
          {item.hint && <span className="hint">{item.hint}</span>}
        </button>
      ))}
    </div>
  );
}
