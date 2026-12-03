//! How a message reaches the listeners of one `onMessage`, in either world.

/// Hands `message` to every listener in `listeners` the way `runtime.onMessage` does, and resolves
/// with the first response: `true` from a listener keeps the channel open for `sendResponse`, as a
/// promise it returns does for its value. Resolves `{ isHandled, isResponded, value, error }`.
pub(super) const DISPATCH: &str = r#"((listeners, message, sender) => new Promise(resolve => {
  let isAsync = false;
  let isDone = false;
  const finish = outcome => {
    if (isDone) return;
    isDone = true;
    resolve({ isHandled: true, ...outcome });
  };
  const respond = value => finish({ isResponded: true, value });
  for (const listener of [...listeners]) {
    let result;
    try {
      result = listener(message, sender, respond);
    } catch (error) {
      console.error(error);
      continue;
    }
    if (result === true) {
      isAsync = true;
    } else if (typeof result?.then === "function") {
      isAsync = true;
      result.then(respond, error => finish({ isResponded: true, error: String(error?.message ?? error) }));
    }
  }
  if (!isAsync && !isDone) {
    isDone = true;
    resolve({ isHandled: listeners.size > 0, isResponded: false });
  }
}))"#;
