import { useCallback, useEffect, useState } from 'react';
import { open as shellOpen } from '@tauri-apps/plugin-shell';
import { ExternalLink, PawPrint, RefreshCw, UserPlus } from 'lucide-react';
import PageHeader from '../../components/PageHeader';
import { Badge, EmptyState, StatCard } from '../../components/ui';
import { api } from '../../lib/tauri';
import { useAppStore } from '../../store';
import type { RaccoonAccountView, RaccoonPoolConfig } from '../../types';

const RACCOON_HOME_URL = 'https://xiaohuanxiong.com/work/home?lang=zh';

function fmtPoints(v: number | null | undefined): string {
  if (v == null || Number.isNaN(v)) return '—';
  return Number.isInteger(v) ? String(v) : v.toFixed(1);
}

export default function RaccoonOverview() {
  const pushToast = useAppStore((s) => s.pushToast);
  const setView = useAppStore((s) => s.setView);
  const [accounts, setAccounts] = useState<RaccoonAccountView[]>([]);
  const [poolCfg, setPoolCfg] = useState<RaccoonPoolConfig | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const [accs, cfg] = await Promise.all([
        api.raccoon.accountsList(),
        api.raccoon.poolConfigGet(),
      ]);
      setAccounts(accs);
      setPoolCfg(cfg);
    } catch (e) {
      pushToast('error', `加载小浣熊概览失败：${String(e)}`);
    } finally {
      setLoading(false);
    }
  }, [pushToast]);

  useEffect(() => {
    void load();
  }, [load]);

  const refreshCredits = async () => {
    setRefreshing(true);
    try {
      const list = await api.raccoon.creditsFetch();
      await load();
      const okCount = list.filter((x) => !x.error).length;
      pushToast('success', `积分刷新完成：${okCount}/${list.length} 个账号获取成功`);
    } catch (e) {
      pushToast('error', `刷新积分失败：${String(e)}`);
    } finally {
      setRefreshing(false);
    }
  };

  const openHome = async () => {
    try {
      await shellOpen(RACCOON_HOME_URL);
    } catch {
      window.open(RACCOON_HOME_URL, '_blank');
    }
  };

  const enabledCount = accounts.filter((a) => a.enabled).length;
  const trustedCount = accounts.filter((a) => a.trusted && !a.needs_relogin).length;
  const totalRemaining = accounts.reduce((sum, a) => sum + (a.credits_remaining ?? 0), 0);

  return (
    <div className="space-y-5">
      <PageHeader
        title="商汤小浣熊（XiaoRaccoon）概述"
        desc="支持 xhx_token / Cookie 一键导入、设备绑定与心跳维护、积分明细与网关一等池调度"
        actions={
          <>
            <button className="btn-outline" onClick={() => void openHome()}>
              <ExternalLink size={15} /> 打开小浣熊官网
            </button>
            <button
              className="btn-primary"
              onClick={() => void refreshCredits()}
              disabled={refreshing || accounts.length === 0}
            >
              <RefreshCw size={15} className={refreshing ? 'animate-spin' : ''} />
              刷新积分
            </button>
          </>
        }
      />

      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-4">
        <StatCard label="账号总数" value={accounts.length} hint={`启用 ${enabledCount} 个`} />
        <StatCard
          label="累计可用积分"
          value={fmtPoints(totalRemaining)}
          hint="含每日 / 月度 / 奖励 / 充值池"
          tone="amber"
        />
        <StatCard
          label="已绑定可信设备"
          value={`${trustedCount}/${accounts.length}`}
          hint="防 200108/200109 风控"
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
          icon={<PawPrint size={28} />}
          title="尚未录入小浣熊账号"
          hint="从浏览器复制 xhx_token（纯 JWT、JSON 或整段 Cookie）即可一键导入，自动解析 UID 与有效期。"
        >
          <button className="btn-primary mt-3" onClick={() => setView('raccoon-accounts')}>
            <UserPlus size={15} /> 前往导入账号
          </button>
        </EmptyState>
      ) : (
        <div className="rounded-xl border border-slate-200 bg-white dark:border-zinc-800 dark:bg-zinc-900/60">
          <div className="flex items-center justify-between border-b border-slate-100 px-4 py-3 dark:border-zinc-800">
            <div className="text-sm font-semibold text-slate-800 dark:text-zinc-100">
              账号积分与设备状态速览
            </div>
            <button
              className="text-xs font-medium text-brand-600 hover:underline dark:text-brand-400"
              onClick={() => setView('raccoon-accounts')}
            >
              管理全部账号 →
            </button>
          </div>
          <div className="overflow-x-auto">
            <table className="w-full text-left text-sm">
              <thead className="border-b border-slate-100 text-xs text-slate-500 dark:border-zinc-800 dark:text-zinc-400">
                <tr>
                  <th className="px-4 py-2.5 font-medium">账号</th>
                  <th className="px-4 py-2.5 font-medium">可用积分</th>
                  <th className="px-4 py-2.5 font-medium">设备绑定状态</th>
                  <th className="px-4 py-2.5 font-medium">每日积分</th>
                  <th className="px-4 py-2.5 font-medium">状态</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-zinc-800">
                {accounts.map((acc) => (
                  <tr key={acc.id} className="hover:bg-slate-50/70 dark:hover:bg-zinc-800/40">
                    <td className="px-4 py-2.5">
                      <div className="font-medium text-slate-800 dark:text-zinc-100">{acc.name}</div>
                      <div className="text-xs text-slate-400 dark:text-zinc-500">
                        {acc.uid || acc.id}
                      </div>
                    </td>
                    <td className="px-4 py-2.5 font-mono text-slate-700 dark:text-zinc-200">
                      <div>{fmtPoints(acc.credits_remaining)}</div>
                      {acc.daily_points != null && (
                        <div className="text-[11px] text-slate-400">
                          日池 {fmtPoints(acc.daily_points)} · 奖励 {fmtPoints(acc.reward_points)}
                        </div>
                      )}
                    </td>
                    <td className="px-4 py-2.5 text-xs">
                      {acc.needs_relogin ? (
                        <Badge tone="red">需网页重登</Badge>
                      ) : acc.trusted ? (
                        <Badge tone="green">已绑定可信</Badge>
                      ) : acc.device_bind_state === 'unbound' ? (
                        <Badge tone="amber">待绑定设备</Badge>
                      ) : (
                        <Badge tone="slate">{acc.device_bind_state || '未检测'}</Badge>
                      )}
                    </td>
                    <td className="px-4 py-2.5 text-xs">
                      {acc.last_daily_status === 'claimed' ? (
                        <Badge tone="green">今日已领</Badge>
                      ) : acc.last_daily_status === 'claimable' ? (
                        <Badge tone="amber">今日可领</Badge>
                      ) : (
                        <span className="text-slate-400">未巡检</span>
                      )}
                    </td>
                    <td className="px-4 py-2.5">
                      <Badge tone={acc.enabled ? 'green' : 'slate'}>
                        {acc.enabled ? '启用' : '停用'}
                      </Badge>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      )}
    </div>
  );
}
