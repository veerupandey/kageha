// A sleeping laptop can leave an apparently open connection and never fire
// visibilitychange. Wall time advances across sleep even when timers pause.
export function watchStreamRecovery(recover: (reason: "resume" | "foreground" | "tick") => void) {
  let lastCheck = Date.now();
  const check = (foreground = false) => {
    if (document.hidden) return;
    const now = Date.now();
    const resumed = now - lastCheck >= 15_000;
    lastCheck = now;
    recover(resumed ? "resume" : foreground ? "foreground" : "tick");
  };
  const foreground = () => check(true);
  const resume = () => {
    lastCheck = Date.now();
    recover("resume");
  };
  const pageshow = (event: PageTransitionEvent) => {
    if (event.persisted) resume();
  };
  const timer = window.setInterval(check, 5_000);
  document.addEventListener("visibilitychange", foreground);
  window.addEventListener("focus", foreground);
  window.addEventListener("online", resume);
  window.addEventListener("pageshow", pageshow);
  return () => {
    window.clearInterval(timer);
    document.removeEventListener("visibilitychange", foreground);
    window.removeEventListener("focus", foreground);
    window.removeEventListener("online", resume);
    window.removeEventListener("pageshow", pageshow);
  };
}
