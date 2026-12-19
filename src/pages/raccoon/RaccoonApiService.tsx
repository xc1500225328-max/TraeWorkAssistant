import { useCallback, useEffect, useState } from 'react';
import { PawPrint, RefreshCw, Server, SlidersHorizontal } from 'lucide-react';
import PageHeader from '../../components/PageHeader';
import { Badge, EmptyState } from '../../components/ui';
import { api } from '../../lib/tauri';
import { useAppStore } from '../../store';
import type { RaccoonModelInfo, RaccoonPoolConfig } from '../../types';

function fmtTokens(n: number | null): string {
  if (!n) return '—';
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(0)}M`;
  if (n >= 1000) return `${Math.round(n / 1000)}K`;
  return String(n);
}

export default function RaccoonApiService() {
  const pushToast = useAppStore((s) => s.pushToast);
  const setShowApiManager = useAppStore((s) => s.setShowApiManager);
  const [poolCfg, setPoolCfg] = useState<RaccoonPoolConfig | null>(null);
  const [models, setModels] = useState<RaccoonModelInfo[]>([]);
  const [syncing, setSyncing] = useState(false);
  const [saving, setSaving] = useState(false);

  const load = useCallback(async () => {
    try {
      const [cfg, list] = await Promise.all([
        api.raccoon.poolConfigGet(),
        api.raccoon.modelsList(),
      ]);
      setPoolCfg(cfg);
      setModels(list);
    } catch (e) {
      pushToast('error', `加载小浣熊资源调度配置失败：${String(e)}`);
    }
  }, [pushToast]);

  useEffect(() => {
    void load();
  }, [load]);

  const toggleEnabled = async () => {
    if (!poolCfg) return;
    setSaving(true);
    try {
      const updated = await api.raccoon.poolConfigSet(!poolCfg.enabled);
      setPoolCfg(updated);
      pushToast('success', updated.enabled ? '已开启小浣熊网关上游池' : '已关闭小浣熊网关上游池');
    } catch (e) {
      pushToast('error', `切换上游开关失败：${String(e)}`);
    } finally {
      setSaving(false);
    }
  };

  const syncModels = async () => {
    setSyncing(true);
    try {
      const list = await api.raccoon.modelsSync();
      setModels(list);
      await load();
      pushToast('success', `已同步 ${list.length} 个小浣熊模型`);
    } catch (e) {
      pushToast('error', `同步小浣熊模型目录失败：${String(e)}`);
    } finally {
      setSyncing(false);
    }
  };

  return (
    <div className="space-y-5">
      <PageHeader
        title="小浣熊资源调度"
        desc="将商汤小浣熊账号池接入本地统一 API 网关（OpenAI / Anthropic / Codex Responses 全协议兼容，自动带设备指纹头）"
        actions={
          <>
            <button className="btn-outline" onClick={() => setShowApiManager(true)}>
              <SlidersHorizontal size={15} /> 全局网关管理
            </button>
            <button className="btn-primary" onClick={() => void syncModels()} disabled={syncing}>
              <RefreshCw size={15} className={syncing ? 'animate-spin' : ''} />
              {syncing ? '同步中…' : '同步小浣熊模型目录'}
            </button>
          </>
        }
      />

      <div className="flex flex-wrap items-center justify-between gap-4 rounded-xl border border-slate-200 bg-white p-4 dark:border-zinc-800 dark:bg-zinc-900/60">
        <div className="flex items-center gap-3">
          <span className="flex h-10 w-10 items-center justify-center rounded-xl bg-emerald-100 text-emerald-600 dark:bg-emerald-500/15 dark:text-emerald-400">
            <Server size={20} />
          </span>
          <div>
            <div className="flex items-center gap-2 text-sm font-semibold text-slate-800 dark:text-zinc-100">
              小浣熊网关上游池
              <Badge tone={poolCfg?.enabled ? 'green' : 'slate'}>
                {poolCfg?.enabled ? '已启用' : '已关闭'}
              </Badge>
            </div>
            <div className="mt-0.5 text-xs text-slate-500 dark:text-zinc-400">
              可用账号 {poolCfg?.enabled_account_count ?? 0} / {poolCfg?.account_count ?? 0} · 前缀锁池支持{' '}
              <code className="font-mono">raccoon/模型名</code>
            </div>
          </div>
        </div>
        <button
          className={poolCfg?.enabled ? 'btn-outline' : 'btn-primary'}
          onClick={() => void toggleEnabled()}
          disabled={saving || !poolCfg}
        >
          {poolCfg?.enabled ? '关闭上游池' : '开启上游池'}
        </button>
      </div>

      {models.length === 0 ? (
        <EmptyState
          icon={<PawPrint size={28} />}
          title="尚未同步小浣熊模型目录"
          hint="导入至少一个有效小浣熊账号后，点击右上角「同步小浣熊模型目录」拉取最新可用模型。"
        />
      ) : (
        <div className="overflow-x-auto rounded-xl border border-slate-200 bg-white dark:border-zinc-800 dark:bg-zinc-900/60">
          <table className="w-full text-left text-sm">
            <thead className="border-b border-slate-100 text-xs text-slate-500 dark:border-zinc-800 dark:text-zinc-400">
              <tr>
                <th className="px-4 py-2.5 font-medium">模型 ID</th>
                <th className="px-4 py-2.5 font-medium">显示名</th>
                <th className="px-4 py-2.5 font-medium">分类 / 倍率</th>
                <th className="px-4 py-2.5 font-medium">上下文</th>
                <th className="px-4 py-2.5 font-medium">能力</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100 dark:divide-zinc-800">
              {models.map((m) => (
                <tr key={m.id} className="hover:bg-slate-50/70 dark:hover:bg-zinc-800/40">
                  <td className="px-4 py-2.5 font-mono text-xs font-semibold text-slate-800 dark:text-zinc-100">
                    {m.id}
                  </td>
                  <td className="px-4 py-2.5 text-slate-700 dark:text-zinc-200">{m.name}</td>
                  <td className="px-4 py-2.5 text-xs text-slate-500">
                    {m.category || '默认'}
                    {m.multiplier != null && (
                      <Badge tone={m.multiplier === 0 ? 'green' : 'slate'} className="ml-1.5">
                        {m.multiplier === 0 ? '免费' : `${m.multiplier}x`}
                      </Badge>
                    )}
                  </td>
                  <td className="px-4 py-2.5 font-mono text-xs text-slate-500">
                    {fmtTokens(m.max_input_tokens)}
                  </td>
                  <td className="px-4 py-2.5">
                    <div className="flex flex-wrap gap-1">
                      {m.supports_tool_call && <Badge tone="blue">Tool Call</Badge>}
                      {m.supports_images && <Badge tone="green">Vision</Badge>}
                    </div>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
