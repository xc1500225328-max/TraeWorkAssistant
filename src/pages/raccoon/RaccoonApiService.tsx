import { useCallback, useEffect, useRef, useState } from 'react';
import {
  Activity, Copy, Eraser, Gauge, Layers, RefreshCw, Save, Search, Settings, SlidersHorizontal,
} from 'lucide-react';
import PageHeader from '../../components/PageHeader';
import { Badge, EmptyState, Modal, Spinner, StatCard } from '../../components/ui';
import { PoolHealthBadges } from '../../components/api/PoolHealthBadges';
import { buildModelCopySnippet } from '../../components/api/clientExamples';
import { copyText } from '../../lib/clipboard';
import { api } from '../../lib/tauri';
import { useAppStore } from '../../store';
import type {
  ApiServiceStatus, PoolStatus, RaccoonAccountView, RaccoonModelInfo, RaccoonPoolConfig,
  RaccoonSettings, UsageDayView,
} from '../../types';

const strategies = [
  ['', '跟随全局'],
  ['expire_first', '积分先过期优先'],
  ['credit_first', '剩余积分多优先'],
  ['fair_rotation', '加权公平轮转'],
  ['random', '随机'],
  ['weighted', '三因子加权随机'],
  ['p2c', 'P2C 随机二选一'],
];

function fmtTokens(n: number | null): string {
  if (!n) return '—';
  if (n >= 1_000_000) return `${n / 1_000_000}M`;
  if (n >= 1000) return `${Math.round(n / 1000)}K`;
  return String(n);
}

// 与 PoolHealthBadges 的就绪条件一致，在途请求不计为异常。
function isHealthy(p: PoolStatus) {
  const expiry = p.credits_expire_at;
  return !p.cooling && !p.disabled && !p.hard_credit &&
    (p.credits == null || p.credits > 0) &&
    (expiry == null || expiry <= 0 || expiry >= Math.floor(Date.now() / 1000));
}

function usePoolStatus() {
  const [gateway, setGateway] = useState<ApiServiceStatus | null>(null);
  const [pool, setPool] = useState<PoolStatus[] | null>(null);
  const sequence = useRef(0);
  const refresh = useCallback(async () => {
    const seq = ++sequence.current;
    const [status, rows] = await Promise.allSettled([
      api.apiServer.status(), api.apiServer.raccoonPoolStatus(),
    ]);
    if (seq !== sequence.current) return;
    const gw = status.status === 'fulfilled' ? status.value : null;
    setGateway(gw);
    setPool(gw?.running && rows.status === 'fulfilled' ? rows.value : null);
  }, []);

  useEffect(() => {
    void refresh();
    const timer = setInterval(() => void refresh(), 3000);
    return () => {
      clearInterval(timer);
      sequence.current++;
    };
  }, [refresh]);
  return { gateway, pool, refresh };
}

function PoolParameters({ config, disabled, onSave }: {
  config: RaccoonPoolConfig;
  disabled: boolean;
  onSave: (params: Parameters<typeof api.raccoon.poolConfigUpdate>[0]) => Promise<boolean>;
}) {
  const toast = useAppStore((s) => s.pushToast);
  // 只记录编辑过的字段，刷新全局参数或账号状态时保留草稿。
  const saved = {
    enabled: config.enabled,
    strategy: config.strategy,
    limit: String(config.account_concurrency_limit),
    reserve: String(config.reserve_credits ?? ''),
  };
  const [changes, setChanges] = useState<Partial<typeof saved>>({});
  const draft = { ...saved, ...changes };
  const dirty = draft.enabled !== saved.enabled || draft.strategy !== saved.strategy ||
    draft.limit !== saved.limit || draft.reserve !== saved.reserve;

  const save = async () => {
    const limit = Number(draft.limit);
    if (!draft.limit || !Number.isInteger(limit) || limit < 0 || limit > 32) {
      return toast('error', '单账号并发上限必须是 0 到 32 之间的整数');
    }
    const reserve = draft.reserve.trim() === '' ? null : Number(draft.reserve);
    if (reserve !== null && (!/^\d*\.?\d+$/.test(draft.reserve.trim()) || !Number.isFinite(reserve))) {
      return toast('error', '保留积分必须是非负数字，留空可跟随全局');
    }
    const ok = await onSave({
      enabled: draft.enabled,
      strategy: draft.strategy,
      accountConcurrencyLimit: limit,
      reserveCredits: reserve,
      resetReserveCredits: reserve === null,
    });
    if (ok) setChanges({});
  };

  return (
    <fieldset className="card min-w-0 space-y-4 p-5" disabled={disabled}>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="flex items-center gap-2 text-sm font-semibold">
          <Gauge size={17} className="text-brand-500" /> 上游开关与调度参数
        </h2>
        <div className="flex items-center gap-2">
          {dirty && <Badge tone="amber">未保存</Badge>}
          <button className="btn-primary !py-1.5 text-xs" disabled={!dirty} onClick={save}>
            <Save size={14} /> 保存
          </button>
        </div>
      </div>
      <label className="flex cursor-pointer items-center gap-2 text-sm">
        <input type="checkbox" role="switch" className="h-4 w-4 accent-emerald-600"
          checked={draft.enabled} onChange={(e) => setChanges({ ...changes, enabled: e.target.checked })} />
        启用小浣熊上游池
      </label>
      <div className="grid grid-cols-2 gap-3">
        <label>
          <span className="label">调度策略</span>
          <select className="input h-9 !py-1" value={draft.strategy}
            onChange={(e) => setChanges({ ...changes, strategy: e.target.value })}>
            {strategies.map(([value, label]) => <option key={value} value={value}>{label}</option>)}
          </select>
        </label>
        <label>
          <span className="label">单账号并发上限（0 = 不限）</span>
          <input type="number" className="input h-9" min={0} max={32} step={1}
            value={draft.limit} onChange={(e) => setChanges({ ...changes, limit: e.target.value })} />
        </label>
      </div>
      <div>
        <div className="mb-1 flex flex-wrap items-center justify-between gap-1">
          <label className="label !mb-0" htmlFor="raccoon-reserve">池级保留积分</label>
          <button className="text-xs text-sky-600 disabled:text-slate-400 dark:text-sky-400 dark:disabled:text-zinc-500"
            disabled={!draft.reserve} onClick={() => setChanges({ ...changes, reserve: '' })}>
            恢复跟随全局
          </button>
        </div>
        <input id="raccoon-reserve" inputMode="decimal" className="input h-9"
          placeholder={`跟随全局（${config.reserve_credits_global}）`} value={draft.reserve}
          onChange={(e) => setChanges({ ...changes, reserve: e.target.value })} />
        <p className="mt-1.5 text-xs leading-5 text-slate-500 dark:text-zinc-400">
          留空跟随全局（当前 {config.reserve_credits_global} 积分），填 0 不保留积分。保存后立即生效。
        </p>
      </div>
    </fieldset>
  );
}

function ModelCatalog({ models, settings, gwPort, loading }: {
  models: RaccoonModelInfo[] | null;
  settings: RaccoonSettings | null;
  gwPort: number | null;
  loading: boolean;
}) {
  const toast = useAppStore((s) => s.pushToast);
  const setView = useAppStore((s) => s.setView);
  const [query, setQuery] = useState('');
  const term = query.trim().toLowerCase();
  const visible = models?.filter((m) =>
    [`raccoon/${m.id}`, m.name, m.category || '默认'].some((s) => s.toLowerCase().includes(term)),
  );

  const copyModel = async (m: RaccoonModelInfo) => {
    if (!gwPort) return;
    const copied = await copyText(buildModelCopySnippet(gwPort, `raccoon/${m.id}`));
    if (copied) toast('success', `已复制 ${m.id} 的接入片段`);
    else toast('error', '复制失败，请重试');
  };

  return (
    <section className="card flex min-w-0 flex-col gap-3 p-5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="flex items-center gap-2 text-sm font-semibold">
          <Layers size={17} className="text-brand-500" /> 模型目录（小浣熊）
          {models && <Badge tone="blue">{term ? `${visible?.length} / ` : ''}{models.length}</Badge>}
        </h2>
        <button className="btn-ghost !px-2 !py-1 text-xs" onClick={() => setView('raccoon-settings')}>
          <Settings size={14} /> 环境配置
        </button>
      </div>
      <div className="flex flex-wrap items-center gap-2 text-xs text-slate-500 dark:text-zinc-400">
        <Badge tone={settings?.catalog_sync_enabled ? 'green' : 'slate'}>
          {!settings ? '定时同步状态未知' : settings.catalog_sync_enabled
            ? `每日 ${settings.catalog_sync_hhmm} 同步` : '定时同步已关闭'}
        </Badge>
        <span>用 <code>raccoon/模型名</code> 指定小浣熊池</span>
      </div>
      <label className="relative flex items-center">
        <Search size={15} className="absolute left-3 text-slate-400" />
        <input className="input h-9 !pl-9" type="search" placeholder="搜索模型 ID、显示名或分类"
          aria-label="搜索模型" value={query} onChange={(e) => setQuery(e.target.value)} />
      </label>
      {!models ? (
        loading ? <Spinner className="mx-auto my-8" /> : <EmptyState title="目录加载失败" hint="请点击顶部「刷新」重试" />
      ) : !models.length ? (
        <EmptyState title="尚未同步小浣熊模型目录" hint="导入有效账号后，点击顶部「同步小浣熊模型目录」。" />
      ) : !visible?.length ? (
        <EmptyState title="没有匹配的模型" hint="请尝试其他关键词" />
      ) : (
        <ul className="max-h-[70vh] divide-y divide-slate-100 overflow-y-auto dark:divide-zinc-800">
          {visible.map((m) => (
            <li key={m.id} className="row-hover flex items-start justify-between gap-2 px-1 py-3">
              <div className="min-w-0">
                <div className="break-all font-mono text-sm font-semibold">{m.id}</div>
                <div className="mt-0.5 break-words text-xs text-slate-500 dark:text-zinc-400">{m.name}</div>
                <div className="mt-2 flex flex-wrap items-center gap-1.5">
                  <Badge>{m.category || '默认'}</Badge>
                  {m.multiplier != null && (
                    <Badge tone={m.multiplier === 0 ? 'green' : 'violet'}>
                      {m.multiplier === 0 ? '免费' : `${m.multiplier}×`}
                    </Badge>
                  )}
                  <span className="text-xs text-slate-500 dark:text-zinc-400">上下文 {fmtTokens(m.max_input_tokens)}</span>
                  {m.supports_tool_call && <Badge tone="blue">Tool Call</Badge>}
                  {m.supports_images && <Badge tone="green">Vision</Badge>}
                </div>
              </div>
              <button className="btn-ghost shrink-0 !p-2" onClick={() => copyModel(m)} disabled={!gwPort}
                title={gwPort ? '一键复制接入片段' : '网关端口未知，请刷新'}
                aria-label={`一键复制接入片段：${m.id}`}>
                <Copy size={15} />
              </button>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

export default function RaccoonApiService() {
  const toast = useAppStore((s) => s.pushToast);
  const setView = useAppStore((s) => s.setView);
  const showApiManager = useAppStore((s) => s.showApiManager);
  const setShowApiManager = useAppStore((s) => s.setShowApiManager);
  const [config, setConfig] = useState<RaccoonPoolConfig | null>(null);
  const [accounts, setAccounts] = useState<RaccoonAccountView[] | null>(null);
  const [models, setModels] = useState<RaccoonModelInfo[] | null>(null);
  const [settings, setSettings] = useState<RaccoonSettings | null>(null);
  const [usage, setUsage] = useState<UsageDayView[] | null>(null);
  const [port, setPort] = useState<number | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState('');
  const [syncing, setSyncing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [clearing, setClearing] = useState(false);
  const [confirmClear, setConfirmClear] = useState(false);
  const { gateway, pool, refresh } = usePoolStatus();
  const running = !!gateway?.running;
  const busy = saving || !!busyId || syncing || clearing;

  const loadSeq = useRef(0);
  const load = useCallback(async () => {
    const seq = ++loadSeq.current;
    setLoading(true);
    const results = await Promise.allSettled([
      api.raccoon.poolConfigGet(), api.raccoon.accountsList(), api.raccoon.modelsList(),
      api.raccoon.settingsGet(), api.apiServer.gatewaySettingsGet(), api.apiServer.raccoonUsageStats(1),
    ]);
    if (seq !== loadSeq.current) return;
    const [cfg, list, catalog, schedule, gw, stats] = results;
    if (cfg.status === 'fulfilled') setConfig(cfg.value);
    if (list.status === 'fulfilled') setAccounts(list.value);
    if (catalog.status === 'fulfilled') setModels(catalog.value);
    setSettings(schedule.status === 'fulfilled' ? schedule.value : null);
    setPort(gw.status === 'fulfilled' ? gw.value.port : null);
    setUsage(stats.status === 'fulfilled' ? stats.value : null);
    const names = ['调度配置', '账号列表', '模型目录', '定时任务', '网关端口', '今日用量'];
    setLoadError(names.filter((_, i) => results[i].status === 'rejected').join('、'));
    setLoading(false);
  }, []);

  useEffect(() => {
    if (!showApiManager) void load();
    return () => { loadSeq.current++; };
  }, [showApiManager, load]);

  const toggleAccount = async (account: RaccoonAccountView) => {
    setBusyId(account.id);
    try {
      const updated = await api.raccoon.accountUpdate({ id: account.id, enabled: !account.enabled });
      setAccounts((rows) => rows?.map((a) => a.id === updated.id ? updated : a) ?? null);
      void refresh();
      toast('success', `${updated.name} 已${updated.enabled ? '启用入池' : '移出账号池'}`);
    } catch (err) {
      toast('error', `更新入池状态失败：${String(err)}`);
    } finally {
      setBusyId(null);
    }
  };

  const savePool = async (params: Parameters<typeof api.raccoon.poolConfigUpdate>[0]) => {
    setSaving(true);
    try {
      setConfig(await api.raccoon.poolConfigUpdate(params));
      void refresh();
      toast('success', '小浣熊调度参数已保存，无需重启网关');
      return true;
    } catch (err) {
      toast('error', `保存调度参数失败：${String(err)}`);
      return false;
    } finally {
      setSaving(false);
    }
  };

  const clearCooldowns = async () => {
    setConfirmClear(false);
    setClearing(true);
    try {
      const count = await api.raccoon.poolClearCooldowns();
      toast('success', `已清除 ${count} 个小浣熊账号的冷却状态`);
      void refresh();
    } catch (err) {
      toast('error', `清除冷却失败：${String(err)}`);
    } finally {
      setClearing(false);
    }
  };

  const syncModels = async () => {
    setSyncing(true);
    try {
      const list = await api.raccoon.modelsSync();
      setModels(list);
      if (list.length) toast('success', `已同步 ${list.length} 个小浣熊模型`);
      else toast('warn', '未获取到模型，请检查小浣熊账号的登录状态');
    } catch (err) {
      toast('error', `同步小浣熊模型目录失败：${String(err)}`);
    } finally {
      setSyncing(false);
    }
  };

  const todayKey = new Date().toLocaleDateString('sv-SE');
  const today = usage?.find((d) => d.date === todayKey);
  const active = today?.accounts.filter((a) => a.requests > 0).length ?? 0;
  // 小浣熊池的 uid 是本地账号 id。需重登的账号仍显示在选择列表，但不会进入运行池。
  const byId = new Map(pool?.map((p) => [p.uid, p]));
  const suspiciousIds = new Set(accounts?.filter((a) => a.device_bind_state === 'suspicious').map((a) => a.id));
  const total = pool?.length ?? accounts?.filter((a) => a.enabled && !a.needs_relogin).length
    ?? config?.enabled_account_count;
  const healthy = pool ? pool.filter((p) => !suspiciousIds.has(p.uid) && isHealthy(p)).length : null;
  const abnormal = pool && healthy !== null ? pool.length - healthy : null;
  const gwPort = running ? gateway.port : port;
  const statusHint = !gateway ? '网关状态未知' : running ? `网关运行中 · 端口 ${gateway.port}` : '网关未运行';

  return (
    <div className="animate-fade-in">
      <PageHeader
        title="小浣熊 · 资源调度"
        desc="管理统一网关的小浣熊账号池与模型目录"
        actions={
          <div className="flex flex-wrap justify-end gap-2 whitespace-nowrap">
            <button className="btn-outline" disabled={busy} onClick={() => setShowApiManager(true)}>
              <SlidersHorizontal size={15} /> 全局网关管理
            </button>
            <button className="btn-outline" disabled={loading || busy} onClick={() => { void load(); void refresh(); }}>
              <RefreshCw size={15} className={loading ? 'animate-spin' : ''} /> 刷新
            </button>
            <button className="btn-primary" disabled={loading || syncing} onClick={syncModels}>
              <RefreshCw size={15} className={syncing ? 'animate-spin' : ''} />
              {syncing ? '同步中…' : '同步小浣熊模型目录'}
            </button>
          </div>
        }
      />

      {loadError && (
        <div role="alert" className="mb-4 rounded-lg bg-amber-50 p-3 text-xs text-amber-800 dark:bg-amber-500/10 dark:text-amber-300">
          {loadError}加载失败，部分数据可能未更新。请点击「刷新」重试。
        </div>
      )}
      <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
        <StatCard label="上游池状态" value={!config ? '—' : config.enabled ? '已启用' : '已关闭'}
          tone={config?.enabled ? 'green' : 'slate'} hint={statusHint} />
        <StatCard label="健康账号 / 入池总数" value={`${healthy ?? '—'} / ${total ?? '—'}`}
          tone="green" hint={pool ? '含正在处理请求的健康账号' : '暂无实时池状态'} />
        <StatCard label="冷却或异常" value={abnormal ?? '—'} tone={abnormal ? 'amber' : 'slate'}
          hint="池内冷却、禁用、设备或积分异常" />
        <StatCard label="今日活跃账号" value={usage ? active : '—'} tone="blue"
          hint={usage ? `今日请求 ${(today?.total_requests ?? 0).toLocaleString()} 次` : '暂无用量数据'} />
      </div>

      <div className="mt-5 grid grid-cols-1 items-start gap-5 lg:grid-cols-2">
        <div className="min-w-0 space-y-5">
          <section className="card p-5">
            <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
              <h2 className="flex items-center gap-2 text-sm font-semibold">
                <Activity size={17} className="text-brand-500" /> 账号池选择与实时状态
              </h2>
              <button className="btn-ghost !px-2 !py-1 text-xs" disabled={!running || clearing || saving || !!busyId}
                onClick={() => setConfirmClear(true)}>
                <Eraser size={14} /> {clearing ? '清除中…' : '清除冷却'}
              </button>
            </div>
            <p className="mb-3 text-xs text-slate-500 dark:text-zinc-400">
              勾选入池，立即生效。{running ? '每 3 秒刷新运行状态。' : '启动网关后可查看实时状态。'}
              {accounts?.some((a) => a.enabled && a.needs_relogin) && '需重登的账号暂不参与调度。'}
            </p>
            {!accounts ? (
              loading ? <Spinner /> : <EmptyState title="账号加载失败" hint="请点击顶部「刷新」重试" />
            ) : !accounts.length ? (
              <EmptyState title="暂无小浣熊账号">
                <button className="btn-outline" onClick={() => setView('raccoon-accounts')}>去导入账号</button>
              </EmptyState>
            ) : (
              <div className="max-h-80 divide-y divide-slate-100 overflow-y-auto dark:divide-zinc-800">
                {accounts.map((a) => {
                  const status = a.enabled && !a.needs_relogin ? byId.get(a.id) : undefined;
                  const credits = status?.credits ?? a.credits_remaining;
                  const suspicious = suspiciousIds.has(a.id);
                  const name = a.name || a.nickname || a.uid || a.id;
                  return (
                    <label key={a.id} className="row-hover flex cursor-pointer items-center gap-3 px-1 py-3">
                      <input type="checkbox" className="h-4 w-4 shrink-0 accent-emerald-600"
                        aria-label={`${name} 入池`} checked={a.enabled} onChange={() => toggleAccount(a)}
                        disabled={loading || !!busyId || clearing || saving} />
                      <div className="min-w-0 flex-1">
                        <div className="flex items-center justify-between gap-2">
                          <span className="truncate text-sm font-medium" title={name}>{name}</span>
                          <span className="shrink-0 text-xs tabular-nums text-slate-500 dark:text-zinc-400">
                            剩余 {credits ?? '—'} 点
                          </span>
                        </div>
                        <div className="mt-1 flex flex-wrap items-center gap-1.5">
                          {busyId === a.id && <Spinner />}
                          {!a.enabled && <Badge>未入池</Badge>}
                          {a.needs_relogin && <Badge tone="red">需网页重登</Badge>}
                          {suspicious && <Badge tone="amber">设备可疑</Badge>}
                          {a.enabled && !a.needs_relogin && !status && (
                            <Badge>{running ? '暂无运行状态' : '已选入池'}</Badge>
                          )}
                          <PoolHealthBadges s={status} running={running && !suspicious} />
                        </div>
                      </div>
                    </label>
                  );
                })}
              </div>
            )}
          </section>

          {config ? (
            <PoolParameters config={config} disabled={loading || saving || !!busyId || clearing} onSave={savePool} />
          ) : (
            <div className="card p-5 text-sm">
              {loading ? <Spinner /> : '调度配置加载失败，请点击顶部「刷新」重试。'}
            </div>
          )}
        </div>
        <ModelCatalog models={models} settings={settings} gwPort={gwPort} loading={loading} />
      </div>

      <Modal open={confirmClear} title="清除小浣熊账号冷却" onClose={() => setConfirmClear(false)}
        footer={
          <>
            <button className="btn-outline" onClick={() => setConfirmClear(false)}>取消</button>
            <button className="btn-danger" disabled={clearing || !running} onClick={clearCooldowns}>确认清除</button>
          </>
        }>
        确认清除小浣熊池所有账号的冷却状态？若上游限流或账号异常仍未解除，请求可能再次失败。
      </Modal>
    </div>
  );
}
