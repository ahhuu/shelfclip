import { useUiStore } from "../stores/useUiStore";

/** 底部非阻断式轻提示组件（普通提示 2 秒消失，带撤销动作提示默认 5 秒消失） */
export function ToastBar() {
  const toast = useUiStore((s) => s.toast);
  const clearToast = useUiStore((s) => s.clearToast);
  if (!toast) return null;

  const classes = ["toast-bar"];
  if (toast.tone !== "default") {
    classes.push(toast.tone);
  }
  if (toast.actionLabel) {
    classes.push("has-action");
  }

  const handleAction = () => {
    const action = toast.onAction;
    clearToast();
    if (action) {
      action();
    }
  };

  return (
    <div className={classes.join(" ")} role="status" aria-live="polite">
      <span>{toast.message}</span>
      {toast.actionLabel && (
        <button
          type="button"
          className="toast-action-btn"
          onClick={handleAction}
        >
          {toast.actionLabel}
        </button>
      )}
    </div>
  );
}
