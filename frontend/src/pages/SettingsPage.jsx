import {useEffect, useRef, useState} from 'react';
import {useMutation, useQuery, useQueryClient} from '@tanstack/react-query';
import {useDashboard} from '../context/DashboardContext';
import {apiGet, apiPost, apiPut} from '../lib/api';
import {t, useLanguagePreference, setLanguagePreference} from '../lib/i18n';
import {ErrorNotice} from '../components/Shared';
import {LoadingStatus, UsageSkeleton} from '../components/UsageSkeleton';
import {PricingPage} from './pricing/PricingPage';

function ProxySettings({settings}) {
  const client = useQueryClient();
  const [draft, setDraft] = useState(null);
  const address = draft ?? settings.data?.proxy_url ?? '';
  const save = useMutation({
    mutationFn: proxy_url => apiPut('/api/settings/proxy', {proxy_url}),
    onSuccess: result => {
      client.setQueryData(['settings'], current => ({...current, proxy_url: result.proxy_url}));
      setDraft(null);
      return client.invalidateQueries({queryKey: ['settings']});
    },
  });
  const busy = settings.isPending || save.isPending;
  function submit(event) {
    event.preventDefault();
    if (!busy) save.mutate(address);
  }
  return <form className="settings-row" onSubmit={submit}>
    <div className="settings-row-label">
      <label htmlFor="proxyUrlInput">{t("settings:localProxy")}</label>
      <p id="proxyUrlHint" className="fine-print">{t("settings:proxyAddressHint")}</p>
    </div>
    <div className="settings-row-value">
      <div className="settings-control settings-control-proxy">
        <input id="proxyUrlInput" className="settings-input" type="text" inputMode="url"
          autoComplete="off" spellCheck="false" placeholder="http://127.0.0.1:7890"
          value={address} disabled={busy} aria-describedby="proxyUrlHint"
          onChange={event => { setDraft(event.target.value); save.reset(); }}/>
        <div className="settings-control-actions">
          <button type="submit" className="button" disabled={busy}>
            {t(save.isPending ? "settings:savingProxy" : "settings:saveProxy")}
          </button>
        </div>
      </div>
      <p role="status" className={save.isSuccess ? "fine-print settings-message" : "sr-only"}>
        {save.isSuccess && t("settings:proxySaved")}
      </p>
      <ErrorNotice error={save.error}/>
    </div>
  </form>;
}

export default function SettingsPage() {
  const {codexHome, saveSettings, settingsSaving, scanning, quotaRefreshing} = useDashboard();
  const [directory, setDirectory] = useState(codexHome || '');
  const [dirty, setDirty] = useState(false);
  const [error, setError] = useState(null);
  const [saved, setSaved] = useState(false);
  const [selecting, setSelecting] = useState(false);
  const selectingRef = useRef(false);
  const language = useLanguagePreference();
  const settings = useQuery({queryKey: ['settings'], queryFn: ({signal}) => apiGet('/api/settings', {signal})});
  useEffect(() => {
    if (!dirty) setDirectory(settings.data?.codex_home ?? codexHome ?? '');
  }, [settings.data?.codex_home, codexHome, dirty]);
  async function selectFolder() {
    if (busy || selectingRef.current) return;
    selectingRef.current = true;
    setSelecting(true);
    setError(null);
    try {
      const result = await apiPost('/api/settings/select-folder', {initial_path: directory.trim()});
      if (result.path) {
        setDirectory(result.path);
        setDirty(true);
        setSaved(false);
      }
    } catch (failure) { setError(failure); }
    finally { selectingRef.current = false; setSelecting(false); }
  }
  async function save(event) {
    event.preventDefault();
    if (busy) return;
    setError(null);
    setSaved(false);
    const path = directory.trim();
    if (!path) { setError(new Error(t("settings:enterTheCodexLogDirectory"))); return; }
    try {
      const result = await saveSettings({codex_home: path});
      setDirectory(result.codex_home);
      setDirty(false);
      setSaved(true);
    } catch (failure) { setError(failure); }
  }
  const busy = settingsSaving || scanning || quotaRefreshing || selecting;
  const loadingDirectory = settings.isPending && !directory && !dirty;
  const directoryMissing = settings.data?.codex_home_exists === false;
  return <><LoadingStatus loading={settings.isPending}/><section className="page settings-page" data-page="settings">
    <section className="panel settings-panel" aria-labelledby="settingsHeading">
      <h2 id="settingsHeading">{t("settings:generalSettings")}</h2>
      <form className="settings-row" onSubmit={save}>
        <div className="settings-row-label">
          <label htmlFor="codexHomeInput">{t("settings:codexLogDirectory")}</label>
        </div>
        <div className="settings-row-value">
          <div className="settings-control settings-control-directory">
            <div className="settings-input-wrap">
              <input id="codexHomeInput" className="settings-input" type="text" autoComplete="off"
                spellCheck="false" value={directory} disabled={busy || loadingDirectory}
                aria-describedby={directoryMissing ? "codexHomeHint" : undefined}
                onChange={event => { setDirectory(event.target.value); setDirty(true); setError(null); setSaved(false); }}/>
              {loadingDirectory && <UsageSkeleton className="usage-settings-directory"/>}
            </div>
            <div className="settings-control-actions">
              <button type="button" className="button" disabled={busy || loadingDirectory} onClick={selectFolder}>
                {t(selecting ? "settings:choosing" : "settings:chooseFolder")}
              </button>
              <button type="submit" className="button primary" disabled={busy || loadingDirectory}>
                {t(settingsSaving ? "settings:savingAndScanning" : "settings:saveAndScan")}
              </button>
            </div>
          </div>
          {directoryMissing && <p id="codexHomeHint" className="fine-print unknown settings-message">
            {t("settings:directoryNotFound")}
          </p>}
          <p role="status" className={saved ? "fine-print settings-message" : "sr-only"}>
            {saved && t("settings:logDirectorySaved")}
          </p>
          <ErrorNotice error={error || settings.error}/>
        </div>
      </form>
      <ProxySettings settings={settings}/>
      <div className="settings-row">
        <div className="settings-row-label">
          <label htmlFor="languageSelect">{t("settings:interfaceLanguage")}</label>
        </div>
        <div className="settings-row-value">
          <select id="languageSelect" className="settings-input settings-language" value={language}
            onChange={event => setLanguagePreference(event.target.value)}>
            <option value="auto">{t("settings:followBrowser")}</option>
            <option value="en">{t('settings:english')}</option>
            <option value="ja">{t('settings:japanese')}</option>
            <option value="zh">{t('settings:chinese')}</option>
          </select>
        </div>
      </div>
    </section>
    <PricingPage />
  </section></>;
}
