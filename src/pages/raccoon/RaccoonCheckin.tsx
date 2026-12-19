import { useCallback, useEffect, useState } from 'react';
import { open as shellOpen } from '@tauri-apps/plugin-shell';
import { ExternalLink, Info, PlayCircle, RefreshCw } from 'lucide-react';
import PageHeader from '../../components/PageHeader';
import { Badge, EmptyState } from '../../components/ui';
import { api } from '../../lib/tauri';
import { useAppStore } from '../../store';
import type { RaccoonDailyStatus } from '../../types';

const RACCOON_HOME_URL = 'https://xiaohuanxiong.com/work/home?lang=zh';

export default function RaccoonCheckin() {
  const pushToast = useAppStore((s) => s.pushToast);
  const [statuses, setStatuses] = useState<RaccoonDailyStatus[]>([]);
  const [checking, setChecking] = useState(false);

  const checkAll = useCallback(async () => {
    setChecking(true);
    try {
      const list = await api.raccoon.dailyStatus();
      setStatuses(list);
      const claimable = list.filter((x) => x.status === 'claimable').length;
      const claimed = list.filter((x) => x.status === 'claimed').length;
      pushToast('success', `巡检完成：已领 ${claimed}，待手动领取 ${claimable}`);
    } catch (e) {
      pushToast('error', `巡检每日积分状态失败：${String(e)}`);
    } finally {
      setChecking(false);
    }
  }, [pushToast]);

  useEffect(() => {
    void checkAll();
  }, [checkAll]);

  const openWebClaim = async () => {
    try {
      await shellOpen(RACCOON_HOME_URL);
    } catch {
      window.open(RACCOON_HOME_URL, '_blank');
    }
  };

  return (
    <div className="space-y-5">
      <PageHeader
        title="小浣熊每日积分巡检"
        desc="查询各账号当日每日积分领取状态（setting_info + 发放流水），待领取账号可一键跳转官方网页完成领取"
        actions={
          <>
            <button className="btn-outline" onClick={() => void openWebClaim()}>
              <ExternalLink size={15} /> 打开官网领取页
            </button>
            <button className="btn-primary" onClick={() => void checkAll()} disabled={checking}>
              <RefreshCw size={15} className={checking ? 'animate-spin' : ''} />
              {checking ? '巡检中…' : '刷新今日状态'}
            </button>
          </>
        }
      />

      <div className="flex items-start gap-2.5 rounded-xl border border-sky-200 bg-sky-50/70 px-4 py-3 text-xs text-sky-800 dark:border-sky-500/30 dark:bg-sky-500/10 dark:text-sky-300">
        <Info size={16} className="mt-0.5 shrink-0" />
        <div className="leading-relaxed">
          小浣熊上游每日积分领取已接入官方滑块人机验证，本工具不绕过验证码：此处自动巡检每个账号今日是否已领、剩余可领点数，对于「待手动领取」的账号请点击右上角「打开官网领取页」在浏览器中手动完成验证领取。
        </div>
      </div>

      {statuses.length === 0 ? (
        <EmptyState
          icon={<PlayCircle size={28} />}
          title="暂无可巡检的小浣熊账号"
          hint="先在「账号管理」导入 xhx_token 后，即可查看每日积分领取状态。"
        />
      ) : (
        <div className="overflow-x-auto rounded-xl border border-slate-200 bg-white dark:border-zinc-800 dark:bg-zinc-900/60">
          <table className="w-full text-left text-sm">
            <thead className="border-b border-slate-100 text-xs text-slate-500 dark:border-zinc-800 dark:text-zinc-400">
              <tr>
                <th className="px-4 py-2.5 font-medium">账号</th>
                <th className="px-4 py-2.5 font-medium">今日状态</th>
                <th className="px-4 py-2.5 font-medium">点数</th>
                <th className="px-4 py-2.5 font-medium">巡检说明</th>
                <th className="px-4 py-2.5 text-right font-medium">操作</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100 dark:divide-zinc-800">
              {statuses.map((st) => (
                <tr key={st.id} className="hover:bg-slate-50/70 dark:hover:bg-zinc-800/40">
                  <td className="px-4 py-2.5 font-medium text-slate-800 dark:text-zinc-100">
                    {st.name}
                  </td>
                  <td className="px-4 py-2.5">
                    {st.status === 'claimed' ? (
                      <Badge tone="green">今日已领</Badge>
                    ) : st.status === 'claimable' ? (
                      <Badge tone="amber">待手动领取</Badge>
                    ) : st.status === 'relogin' ? (
                      <Badge tone="red">会话需重登</Badge>
                    ) : st.status === 'error' ? (
                      <Badge tone="red">查询异常</Badge>
                    ) : (
                      <Badge tone="slate">状态未知</Badge>
                    )}
                  </td>
                  <td className="px-4 py-2.5 font-mono text-slate-700 dark:text-zinc-200">
                    {st.points != null ? st.points : '—'}
                  </td>
                  <td className="px-4 py-2.5 text-xs text-slate-500 dark:text-zinc-400">
                    {st.message}
                  </td>
                  <td className="px-4 py-2.5 text-right">
                    {st.status === 'claimable' && (
                      <button
                        className="btn-outline px-2.5 py-1 text-xs"
                        onClick={() => void openWebClaim()}
                      >
                        <ExternalLink size={12} /> 去网页领取
                      </button>
                    )}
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
