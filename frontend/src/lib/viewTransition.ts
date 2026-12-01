/**
 * Executes a UI state transition immediately so heavy DOM views never stall
 * waiting on a full-viewport View Transitions snapshot/cross-fade.
 */
export function withViewTransition(fn: () => void | Promise<void>): void {
  void fn();
}
