import { useCallback, useEffect, useState } from 'react';
import { CheckCircle2, PlayCircle, RefreshCw, XCircle } from 'lucide-react';
import PageHeader from '../../components/PageHeader';
import { Badge, EmptyState } from '../../components/ui';
import { api } from '../../lib/tauri';
import { useAppStore } from '../../store';
import type { MiniMaxCheckinRecord, MiniMaxCheckinSummary } from '../../types';

export default function MiniMaxCheckin() {
  const pushToast = useAppStore((s) => s.pushToast);
  const [records, setRecords] = useState<MiniMaxCheckinRecord[]>([]);
  const [skipCheckedIn, setSkipCheckedIn] = useState(true);
  const [running, setRunning] = useState(false);
  const [progressLines, setProgressLines] = useState<string[]>([]);
  const [lastSummary, setLastSummary] = useState<MiniMaxCheckinSummary | null>(null);

  const load = useCallback(async () => {
    try {
      setRecords(await api.minimax.checkinResults(30));
    } catch (e) {
      pushToast('error', `加载签到历史失败：${String(e)}`);
    }
  }, [pushToast]);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    let unsub: (() => void) | undefined;
    let alive = true;
    void api.minimax.onCheckinProgress((line) => {
      if (alive) setProgressLines((prev) => [...prev.slice(-40), line]);
    }).then((u) => {
      if (alive) unsub = u;
      else u();
    });
    return () => {
      alive = false;
      unsub?.();
    };
  }, []);

  const startCheckin = async () => {
    setRunning(true);
    setProgressLines([]);
    try {
      const summary = await api.minimax.checkinStart({ skipCheckedIn });
      setLastSummary(summary);
      pushToast(
        'success',
        `签到完成：新签 ${summary.claimed}，已签 ${summary.already}，跳过 ${summary.skipped}，失败 ${summary.failed}`,
      );
      await load();
    } catch (e) {
      pushToast('error', `批量签到失败：${String(e)}`);
    } finally {
      setRunning(false);
    }
  };

  return (
    <div className="space-y-5">
      <PageHeader
        title="MiniMax Code 每日签到"
        desc="调用官方公共网关签到接口（每日 400+ 积分，第 4/7 天更高），401 时自动刷新 Token 重试"
        actions={
          <>
            <label className="inline-flex cursor-pointer items-center gap-2 text-xs text-slate-600 dark:text-zinc-300">
              <input
                type="checkbox"
                checked={skipCheckedIn}
                onChange={(e) => setSkipCheckedIn(e.target.checked)}
                className="rounded border-slate-300"
              />
              跳过今日已签
            </label>
            <button className="btn-outline" onClick={() => void load()} disabled={running}>
              <RefreshCw size={15} /> 刷新记录
            </button>
            <button className="btn-primary" onClick={() => void startCheckin()} disabled={running}>
              <PlayCircle size={15} /> {running ? '签到中…' : '立即批量签到'}
            </button>
          </>
        }
      />

      {lastSummary && (
        <div className="flex flex-wrap items-center gap-3 rounded-xl border border-emerald-200 bg-emerald-50/70 px-4 py-3 text-xs text-emerald-800 dark:border-emerald-500/30 dark:bg-emerald-500/10 dark:text-emerald-300">
          <CheckCircle2 size={15} />
          <span>总计 {lastSummary.total}</span>
          <span>新签 {lastSummary.claimed}</span>
          <span>已签 {lastSummary.already}</span>
          <span>跳过 {lastSummary.skipped}</span>
          <span>失败 {lastSummary.failed}</span>
          <span className="font-semibold">本轮新增 +{lastSummary.total_points} 积分</span>
        </div>
      )}

      {progressLines.length > 0 && (
        <div className="rounded-xl border border-slate-200 bg-slate-950 p-3 font-mono text-xs text-slate-200 dark:border-zinc-800">
          {progressLines.map((l, idx) => (
            <div key={idx} className="leading-relaxed">
              {l}
            </div>
          ))}
        </div>
      )}

      {records.length === 0 ? (
        <EmptyState
          icon={<PlayCircle size={28} />}
          title="暂无签到记录"
          hint="点击右上角「立即批量签到」即可开始每日签到。"
        />
      ) : (
        <div className="overflow-x-auto rounded-xl border border-slate-200 bg-white dark:border-zinc-800 dark:bg-zinc-900/60">
          <table className="w-full text-left text-sm">
            <thead className="border-b border-slate-100 text-xs text-slate-500 dark:border-zinc-800 dark:text-zinc-400">
              <tr>
                <th className="px-4 py-2.5 font-medium">时间</th>
                <th className="px-4 py-2.5 font-medium">账号</th>
                <th className="px-4 py-2.5 font-medium">区域</th>
                <th className="px-4 py-2.5 font-medium">结果</th>
                <th className="px-4 py-2.5 font-medium">积分</th>
                <th className="px-4 py-2.5 font-medium">说明</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100 dark:divide-zinc-800">
              {records.map((rec) => (
                <tr key={rec.id} className="hover:bg-slate-50/70 dark:hover:bg-zinc-800/40">
                  <td className="px-4 py-2.5 font-mono text-xs text-slate-500">{rec.time}</td>
                  <td className="px-4 py-2.5 font-medium text-slate-800 dark:text-zinc-100">
                    {rec.name}
                  </td>
                  <td className="px-4 py-2.5">
                    <Badge tone={rec.region === 'en' ? 'blue' : 'slate'}>
                      {rec.region.toUpperCase()}
                    </Badge>
                  </td>
                  <td className="px-4 py-2.5">
                    {rec.status === 'claimed' ? (
                      <Badge tone="green">新签成功</Badge>
                    ) : rec.status === 'already' ? (
                      <Badge tone="blue">当日已签</Badge>
                    ) : rec.status === 'skipped' ? (
                      <Badge tone="slate">跳过</Badge>
                    ) : (
                      <Badge tone="red">
                        <XCircle size={12} /> 失败
                      </Badge>
                    )}
                  </td>
                  <td className="px-4 py-2.5 font-mono text-slate-700 dark:text-zinc-200">
                    {rec.credit != null ? `+${rec.credit}` : '—'}
                  </td>
                  <td className="px-4 py-2.5 text-xs text-slate-500 dark:text-zinc-400">
                    {rec.message}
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
