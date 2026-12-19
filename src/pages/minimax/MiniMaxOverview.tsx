import { useCallback, useEffect, useState } from 'react';
import {
  PlayCircle,
  RefreshCw,
  UserPlus,
  Zap,
} from 'lucide-react';
import PageHeader from '../../components/PageHeader';
import { Badge, EmptyState, StatCard } from '../../components/ui';
import { api } from '../../lib/tauri';
import { useAppStore } from '../../store';
import type { MiniMaxAccountView, MiniMaxCreditSnapshot, MiniMaxPoolConfig } from '../../types';

function fmtCredits(v: number | null | undefined): string {
  if (v == null || Number.isNaN(v)) return '—';
  return Number.isInteger(v) ? String(v) : v.toFixed(1);
}

function fmtDate(ts: number | null | undefined): string {
  if (!ts || ts <= 0) return '长期';
  const d = new Date(ts * 1000);
  return `${d.getMonth() + 1}-${String(d.getDate()).padStart(2, '0')} ${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

export default function MiniMaxOverview() {
  const pushToast = useAppStore((s) => s.pushToast);
  const setView = useAppStore((s) => s.setView);
  const [accounts, setAccounts] = useState<MiniMaxAccountView[]>([]);
  const [poolCfg, setPoolCfg] = useState<MiniMaxPoolConfig | null>(null);
  const [snapshots, setSnapshots] = useState<MiniMaxCreditSnapshot[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshingCredits, setRefreshingCredits] = useState(false);
  const [checkingIn, setCheckingIn] = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const [accs, cfg] = await Promise.all([
        api.minimax.accountsList(),
        api.minimax.poolConfigGet(),
      ]);
      setAccounts(accs);
      setPoolCfg(cfg);
    } catch (e) {
      pushToast('error', `加载 MiniMax 概览失败：${String(e)}`);
    } finally {
      setLoading(false);
    }
  }, [pushToast]);

  useEffect(() => {
    void load();
  }, [load]);

  const handleFetchCredits = async () => {
    setRefreshingCredits(true);
    try {
      const list = await api.minimax.creditsFetch();
      setSnapshots(list);
      await load();
      const okCount = list.filter((x) => !x.error).length;
      pushToast('success', `积分刷新完成：${okCount}/${list.length} 个账号获取成功`);
    } catch (e) {
      pushToast('error', `刷新积分失败：${String(e)}`);
    } finally {
      setRefreshingCredits(false);
    }
  };

  const handleQuickCheckin = async () => {
    setCheckingIn(true);
    try {
      const res = await api.minimax.checkinStart({ skipCheckedIn: true });
      await load();
      pushToast(
        'success',
        `MiniMax 签到完成：新签 ${res.claimed}，已签 ${res.already}，失败 ${res.failed}（+${fmtCredits(res.total_points)} 积分）`,
      );
    } catch (e) {
      pushToast('error', `签到失败：${String(e)}`);
    } finally {
      setCheckingIn(false);
    }
  };

  const enabledCount = accounts.filter((a) => a.enabled).length;
  const totalRemaining = accounts.reduce((sum, a) => sum + (a.credits_remaining ?? 0), 0);
  const checkedToday = accounts.filter(
    (a) => a.last_checkin_status === 'claimed' || a.last_checkin_status === 'already',
  ).length;

  return (
    <div className="space-y-5">
      <PageHeader
        title="MiniMax Code 概述"
        desc="支持 CN / EN 双区 OAuth2 设备码登录、每日签到领积分与网关一等池统一调度"
        actions={
          <>
            <button
              className="btn-outline"
              onClick={() => void handleFetchCredits()}
              disabled={refreshingCredits || accounts.length === 0}
            >
              <RefreshCw size={15} className={refreshingCredits ? 'animate-spin' : ''} />
              刷新积分
            </button>
            <button
              className="btn-primary"
              onClick={() => void handleQuickCheckin()}
              disabled={checkingIn || accounts.length === 0}
            >
              <PlayCircle size={15} />
              {checkingIn ? '签到中…' : '一键签到'}
            </button>
          </>
        }
      />

      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-4">
        <StatCard
          label="账号总数"
          value={accounts.length}
          hint={`启用 ${enabledCount} 个`}
        />
        <StatCard
          label="累计剩余积分"
          value={fmtCredits(totalRemaining)}
          hint="来自积分账本 / 会员汇总"
          tone="amber"
        />
        <StatCard
          label="最近签到通过"
          value={`${checkedToday}/${accounts.length}`}
          hint="含新签与当日已签"
          tone="green"
        />
        <StatCard
          label="网关上游状态"
          value={poolCfg?.enabled ? '已开启' : '未开启'}
          hint={`目录模型 ${poolCfg?.model_count ?? 0} 个`}
          tone={poolCfg?.enabled ? 'blue' : 'slate'}
        />
      </div>

      {!loading && accounts.length === 0 ? (
        <EmptyState
          icon={<Zap size={28} />}
          title="尚未录入 MiniMax Code 账号"
          hint="支持一键浏览器 OAuth2 设备码登录（自动获取 refresh_token），或手动粘贴 access_token 入池。"
        >
          <button className="btn-primary mt-3" onClick={() => setView('minimax-accounts')}>
            <UserPlus size={15} /> 前往添加账号
          </button>
        </EmptyState>
      ) : (
        <div className="rounded-xl border border-slate-200 bg-white dark:border-zinc-800 dark:bg-zinc-900/60">
          <div className="flex items-center justify-between border-b border-slate-100 px-4 py-3 dark:border-zinc-800">
            <div className="text-sm font-semibold text-slate-800 dark:text-zinc-100">
              账号积分与签到速览
            </div>
            <button
              className="text-xs font-medium text-brand-600 hover:underline dark:text-brand-400"
              onClick={() => setView('minimax-accounts')}
            >
              管理全部账号 →
            </button>
          </div>
          <div className="overflow-x-auto">
            <table className="w-full text-left text-sm">
              <thead className="border-b border-slate-100 text-xs text-slate-500 dark:border-zinc-800 dark:text-zinc-400">
                <tr>
                  <th className="px-4 py-2.5 font-medium">账号</th>
                  <th className="px-4 py-2.5 font-medium">区域</th>
                  <th className="px-4 py-2.5 font-medium">剩余积分</th>
                  <th className="px-4 py-2.5 font-medium">最近签到</th>
                  <th className="px-4 py-2.5 font-medium">状态</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-zinc-800">
                {accounts.map((acc) => {
                  const snap = snapshots.find((s) => s.id === acc.id);
                  return (
                    <tr key={acc.id} className="hover:bg-slate-50/70 dark:hover:bg-zinc-800/40">
                      <td className="px-4 py-2.5">
                        <div className="font-medium text-slate-800 dark:text-zinc-100">{acc.name}</div>
                        <div className="text-xs text-slate-400 dark:text-zinc-500">
                          {acc.account || acc.account_id || acc.id}
                        </div>
                      </td>
                      <td className="px-4 py-2.5">
                        <Badge tone={acc.region === 'en' ? 'blue' : 'slate'}>
                          {acc.region.toUpperCase()}
                        </Badge>
                      </td>
                      <td className="px-4 py-2.5 font-mono text-slate-700 dark:text-zinc-200">
                        <div>{fmtCredits(acc.credits_remaining)}</div>
                        {snap?.cycle_end && (
                          <div className="text-[11px] text-slate-400">
                            最早到期 {fmtDate(snap.cycle_end)}
                          </div>
                        )}
                      </td>
                      <td className="px-4 py-2.5 text-xs">
                        {acc.last_checkin_status === 'claimed' ? (
                          <Badge tone="green">
                            新签 {acc.last_checkin_credit != null ? `+${acc.last_checkin_credit}` : ''}
                          </Badge>
                        ) : acc.last_checkin_status === 'already' ? (
                          <Badge tone="blue">当日已签</Badge>
                        ) : acc.last_checkin_status === 'failed' ? (
                          <Badge tone="red">失败</Badge>
                        ) : (
                          <span className="text-slate-400">未签到</span>
                        )}
                      </td>
                      <td className="px-4 py-2.5">
                        <Badge tone={acc.enabled ? 'green' : 'slate'}>
                          {acc.enabled ? '启用' : '停用'}
                        </Badge>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        </div>
      )}
    </div>
  );
}
