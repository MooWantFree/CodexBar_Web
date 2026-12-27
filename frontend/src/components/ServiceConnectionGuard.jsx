import {createContext, useEffect, useRef, useState} from 'react';
import {t, useLocale} from "../lib/i18n";

const HEARTBEAT_INTERVAL = 3000;
const HEARTBEAT_TIMEOUT = 2000;
export const UsageRevisionContext = createContext(null);
export const PricingRevisionContext = createContext(null);

export default function ServiceConnectionGuard({children}) {
  useLocale();
  const [offline, setOffline] = useState(false);
  const [dismissed, setDismissed] = useState(false);
  const [usageRevision, setUsageRevision] = useState(null);
  const [pricingRevision, setPricingRevision] = useState(null);
  const dialog = useRef(null);

  useEffect(() => {
    let stopped = false;
    let failures = 0;
    let nextCheck;
    let timeout;
    let controller;
    let events;
    let received = 0;
    let supportsPush = false;

    function subscribe() {
      if (!supportsPush || document.hidden || stopped || typeof EventSource === 'undefined') {
        events?.close();
        events = undefined;
      } else if (!events) {
        const source = new EventSource('/api/usage-events');
        events = source;
        source.onmessage = message => {
          if (source !== events || !message.data) return;
          received += 1;
          setUsageRevision(message.data);
        };
      }
    }

    async function check() {
      const before = received;
      controller = new AbortController();
      timeout = setTimeout(() => controller.abort(), HEARTBEAT_TIMEOUT);
      try {
        const response = await fetch('/api/health', {cache: 'no-store', signal: controller.signal});
        const health = response.ok ? await response.json() : null;
        if (health?.status !== 'ok') throw new Error('Service unavailable');
        if (stopped) return;
        failures = 0;
        // A live event can arrive while an older heartbeat is in flight.
        if (before === received) setUsageRevision(health.usage_revision ?? null);
        setPricingRevision(health.pricing_revision ?? null);
        supportsPush = health.usage_push === true;
        subscribe();
        setOffline(false);
        setDismissed(false);
      } catch {
        // Ignore one transient failure. Keep checking even after manual dismissal.
        if (!stopped && ++failures >= 2) setOffline(true);
      } finally {
        clearTimeout(timeout);
        if (!stopped) nextCheck = setTimeout(check, HEARTBEAT_INTERVAL);
      }
    }

    document.addEventListener('visibilitychange', subscribe);
    check();
    return () => {
      stopped = true;
      document.removeEventListener('visibilitychange', subscribe);
      subscribe();
      clearTimeout(nextCheck);
      clearTimeout(timeout);
      controller.abort();
    };
  }, []);

  const showNotice = offline && !dismissed;
  useEffect(() => {
    if (!showNotice) return;
    const element = dialog.current;
    // A native modal also covers open date-picker dialogs and traps keyboard focus.
    element.showModal();
    document.body.classList.add('service-offline');
    return () => {
      element.close();
      document.body.classList.remove('service-offline');
    };
  }, [showNotice]);

  return <UsageRevisionContext.Provider value={usageRevision}>
    <PricingRevisionContext.Provider value={pricingRevision}>{children}</PricingRevisionContext.Provider>
    {showNotice && <dialog ref={dialog} className="service-offline-dialog" role="alertdialog"
    aria-modal="true" aria-labelledby="service-offline-title" aria-describedby="service-offline-description"
    onCancel={() => setDismissed(true)}>
    <div className="service-offline-icon" aria-hidden="true">!</div>
    <h2 id="service-offline-title">{t("connection:serviceIsUnavailable")}</h2>
    <p id="service-offline-description">{t("connection:reconnectHint")}</p>
    <button className="button" autoFocus onClick={() => setDismissed(true)}>{t("connection:dismissNotice")}</button>
  </dialog>}</UsageRevisionContext.Provider>;
}
