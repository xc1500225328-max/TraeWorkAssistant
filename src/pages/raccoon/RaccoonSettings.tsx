import { useEffect, useState } from 'react';
import { Activity, Clock, RefreshCw, RotateCcw, Save, ShieldAlert } from 'lucide-react';
import PageHeader from '../../components/PageHeader';
import { Badge, Spinner } from '../../components/ui';
import { api } from '../../lib/tauri';
import { useAppStore } from '../../store';
import type { RaccoonSettings as Settings } from '../../types';

const validTime = (s: string) => /^([01]\d|2[0-3]):[0-5]\d$/.test(s);
const validInterval = (n: number) => Number.isInteger(n) && n >= 1 && n <= 24;

function validationError(s: Settings) {
  if (!validInterval(s.heartbeat_interval_hours)) return '心跳间隔必须是 1 到 24 之间的整数小时';
  if (!validInterval(s.credits_sync_interval_hours)) return '积分刷新间隔必须是 1 到 24 之间的整数小时';
  if (!validTime(s.catalog_sync_hhmm)) return '请按 HH:MM 格式填写模型目录同步时间';
  if (!validTime(s.daily_check_hhmm)) return '请按 HH:MM 格式填写每日积分巡检时间';
  return null;
}

function Toggle({ label, checked, onChange }: {
  label: string;
  checked: boolean;
  onChange: (enabled: boolean) => void;
}) {
  return (
    <label className="flex cursor-pointer items-center justify-between gap-3 text-sm font-medium">
      {label}
      <input type="checkbox" role="switch" className="peer sr-only" checked={checked}
        onChange={(e) => onChange(e.target.checked)} />
      <span className="flex h-5 w-9 shrink-0 items-center rounded-full bg-slate-300 p-0.5 transition-colors after:h-4 after:w-4 after:rounded-full after:bg-white after:shadow after:transition-transform peer-checked:bg-emerald-500 peer-checked:after:translate-x-4 peer-focus-visible:ring-2 peer-focus-visible:ring-sky-400 dark:bg-zinc-600 dark:peer-checked:bg-emerald-500" />
    </label>
  );
}

function IntervalInput({ label, hours, onChange }: {
  label: string;
  hours: number;
  onChange: (hours: number) => void;
}) {
  return (
    <label className="flex items-center gap-2 text-xs text-slate-500 dark:text-zinc-400">
      每
      <input type="number" min={1} max={24} step={1} className="input h-9 !w-20"
        aria-label={label} aria-invalid={!validInterval(hours)}
        value={Number.isNaN(hours) ? '' : hours} onChange={(e) => onChange(e.target.valueAsNumber)} />
      小时
    </label>
  );
}

export default function RaccoonSettings() {
  const toast = useAppStore((s) => s.pushToast);
  const [saved, setSaved] = useState<Settings | null>(null);
  const [draft, setDraft] = useState<Settings | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [saving, setSaving] = useState(false);
  const [task, setTask] = useState<'heartbeat' | 'credits' | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoadError(null);
    api.raccoon.settingsGet().then((settings) => {
      if (cancelled) return;
      setSaved(settings);
      setDraft(settings);
    }).catch((err) => {
      if (!cancelled) setLoadError(String(err));
    });
    return () => { cancelled = true; };
  }, [attempt]);

  const dirty = saved && draft && (Object.keys(saved) as (keyof Settings)[]).some(
    (key) => saved[key] !== draft[key],
  );

  const save = async () => {
    if (!draft || !dirty || loadError !== null || saving) return;
    const error = validationError(draft);
    if (error) return toast('error', error);
    setSaving(true);
    try {
      const updated = await api.raccoon.settingsSet(draft);
      setSaved(updated);
      setDraft(updated);
      toast('success', '小浣熊环境配置已保存');
    } catch (err) {
      toast('error', `保存配置失败：${String(err)}`);
    } finally {
      setSaving(false);
    }
  };

  const runTask = async (action: 'heartbeat' | 'credits') => {
    if (task) return;
    setTask(action);
    try {
      if (action === 'heartbeat') {
        const results = await api.raccoon.heartbeatAll();
        if (!results.length) return toast('info', '当前没有可执行心跳的账号');
        const relogin = results.filter((r) => r.needs_relogin || r.device_bind_state === 'suspicious').length;
        const trusted = results.filter((r) => r.trusted && !r.needs_relogin && r.device_bind_state !== 'suspicious').length;
        toast(trusted === results.length ? 'success' : 'warn',
          `心跳检查 ${results.length} 个账号：可信 ${trusted}，需重登 ${relogin}，待检查 ${results.length - relogin - trusted}`);
      } else {
        const results = await api.raccoon.creditsFetch();
        if (!results.length) return toast('info', '当前没有可刷新积分的账号');
        const failed = results.filter((r) => r.error).length;
        toast(failed ? 'warn' : 'success', `积分刷新完成：成功 ${results.length - failed}，失败 ${failed}`);
      }
    } catch (err) {
      toast('error', `${action === 'heartbeat' ? '全员心跳' : '刷新积分'}失败：${String(err)}`);
    } finally {
      setTask(null);
    }
  };

  return (
    <div className="animate-fade-in">
      <PageHeader
        title="小浣熊 · 环境配置"
        desc="管理设备保活、诊断记录和后台定时任务"
        actions={
          <>
            {dirty && <Badge tone="amber">未保存</Badge>}
            <button className="btn-outline" disabled={!dirty || saving} onClick={() => setDraft(saved)}>
              <RotateCcw size={15} /> 撤销
            </button>
            <button className="btn-primary" disabled={!dirty || saving} onClick={save}>
              <Save size={15} /> {saving ? '保存中…' : '保存'}
            </button>
          </>
        }
      />
      <div className="mb-4 flex items-start gap-2 rounded-lg border border-amber-200 bg-amber-50 p-3 text-xs leading-5 text-amber-800 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-300">
        <ShieldAlert size={16} className="mt-0.5 shrink-0" />
        小浣熊通过网页 Token / Cookie 接入。领取每日积分需要在官网完成滑块人机验证，本工具仅巡检并提醒，不绕过验证码。
      </div>

      {loadError !== null ? (
        <div className="card flex items-center justify-between gap-4 p-5 text-sm" role="alert">
          <span className="break-all text-rose-500">加载环境配置失败：{loadError}</span>
          <button className="btn-outline shrink-0" onClick={() => setAttempt((n) => n + 1)}>
            <RefreshCw size={15} /> 重试
          </button>
        </div>
      ) : !draft ? (
        <div className="flex items-center justify-center gap-2 py-12 text-sm text-slate-500">
          <Spinner /> 正在加载环境配置…
        </div>
      ) : (
        <fieldset disabled={saving} className="grid min-w-0 items-start gap-4 md:grid-cols-2">
          <section className="card space-y-4 p-5">
            <h2 className="flex items-center gap-2 font-medium">
              <Activity size={17} className="text-emerald-500" /> 保活与诊断
            </h2>
            <div>
              <Toggle label="定时设备心跳保活" checked={draft.heartbeat_enabled}
                onChange={(heartbeat_enabled) => setDraft({ ...draft, heartbeat_enabled })} />
              <p className="mt-1 text-xs leading-5 text-slate-500 dark:text-zinc-400">
                仅检查已启用的账号，跳过需重登或设备可疑的会话。
              </p>
              <div className="mt-3 flex flex-wrap items-center justify-between gap-2">
                <IntervalInput label="心跳间隔（小时）" hours={draft.heartbeat_interval_hours}
                  onChange={(heartbeat_interval_hours) => setDraft({ ...draft, heartbeat_interval_hours })} />
                <button className="btn-outline text-xs" disabled={!!task} onClick={() => runTask('heartbeat')}>
                  {task === 'heartbeat' ? <Spinner /> : <Activity size={14} />} 立即全员心跳
                </button>
              </div>
            </div>
            <div className="border-t border-slate-100 pt-4 dark:border-zinc-800">
              <Toggle label="诊断落盘" checked={draft.diag_enabled}
                onChange={(diag_enabled) => setDraft({ ...draft, diag_enabled })} />
              <p className="mt-1 text-xs leading-5 text-slate-500 dark:text-zinc-400">
                将诊断信息写入本地文件。建议仅在排查问题时开启，完成后及时关闭。
              </p>
            </div>
          </section>

          <section className="card space-y-4 p-5">
            <h2 className="flex items-center gap-2 font-medium">
              <Clock size={17} className="text-sky-500" /> 后台定时任务
            </h2>
            <div>
              <Toggle label="积分余额定时刷新" checked={draft.credits_sync_enabled}
                onChange={(credits_sync_enabled) => setDraft({ ...draft, credits_sync_enabled })} />
              <div className="mt-3 flex flex-wrap items-center justify-between gap-2">
                <IntervalInput label="积分刷新间隔（小时）" hours={draft.credits_sync_interval_hours}
                  onChange={(credits_sync_interval_hours) => setDraft({ ...draft, credits_sync_interval_hours })} />
                <button className="btn-outline text-xs" disabled={!!task} onClick={() => runTask('credits')}>
                  {task === 'credits' ? <Spinner /> : <RefreshCw size={14} />} 立即刷新积分
                </button>
              </div>
            </div>
            <div className="border-t border-slate-100 pt-4 dark:border-zinc-800">
              <Toggle label="模型目录每日定时同步" checked={draft.catalog_sync_enabled}
                onChange={(catalog_sync_enabled) => setDraft({ ...draft, catalog_sync_enabled })} />
              <label className="mt-3 flex items-center gap-2 text-xs text-slate-500 dark:text-zinc-400">
                每日同步时间
                <input className="input h-9 !w-32" type="time" value={draft.catalog_sync_hhmm}
                  onChange={(e) => setDraft({ ...draft, catalog_sync_hhmm: e.target.value })} />
              </label>
            </div>
            <div className="border-t border-slate-100 pt-4 dark:border-zinc-800">
              <Toggle label="每日积分待领巡检提醒" checked={draft.daily_check_enabled}
                onChange={(daily_check_enabled) => setDraft({ ...draft, daily_check_enabled })} />
              <label className="mt-3 flex items-center gap-2 text-xs text-slate-500 dark:text-zinc-400">
                每日巡检时间
                <input className="input h-9 !w-32" type="time" value={draft.daily_check_hhmm}
                  onChange={(e) => setDraft({ ...draft, daily_check_hhmm: e.target.value })} />
              </label>
            </div>
          </section>
        </fieldset>
      )}
    </div>
  );
}
