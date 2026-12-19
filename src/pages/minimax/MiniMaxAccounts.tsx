import { useCallback, useEffect, useRef, useState } from 'react';
import { open as shellOpen } from '@tauri-apps/plugin-shell';
import {
  CheckCircle2,
  Coins,
  Copy,
  ExternalLink,
  KeyRound,
  Loader2,
  Pencil,
  Plus,
  RefreshCw,
  Trash2,
  Zap,
} from 'lucide-react';
import PageHeader from '../../components/PageHeader';
import { Badge, EmptyState, Modal } from '../../components/ui';
import { api } from '../../lib/tauri';
import { useAppStore } from '../../store';
import type { MiniMaxAccountView, MiniMaxOAuthSession } from '../../types';

function fmtExpire(ts: number): string {
  if (!ts || ts <= 0) return '未知';
  const diff = ts - Math.floor(Date.now() / 1000);
  if (diff <= 0) return '已过期';
  const hours = Math.floor(diff / 3600);
  const mins = Math.floor((diff % 3600) / 60);
  return hours > 0 ? `${hours}h ${mins}m` : `${mins}m`;
}

export default function MiniMaxAccounts() {
  const pushToast = useAppStore((s) => s.pushToast);
  const [accounts, setAccounts] = useState<MiniMaxAccountView[]>([]);
  const [loading, setLoading] = useState(true);
  const [busyId, setBusyId] = useState<string | null>(null);

  // OAuth2 设备码登录状态
  const [showOAuth, setShowOAuth] = useState(false);
  const [oauthRegion, setOAuthRegion] = useState<'cn' | 'en'>('cn');
  const [oauthStarting, setOAuthStarting] = useState(false);
  const [oauthSession, setOAuthSession] = useState<MiniMaxOAuthSession | null>(null);
  const [oauthStatusText, setOAuthStatusText] = useState('');
  const pollTimerRef = useRef<number | null>(null);

  // 手动导入弹窗
  const [showManual, setShowManual] = useState(false);
  const [manualName, setManualName] = useState('');
  const [manualToken, setManualToken] = useState('');
  const [manualRefresh, setManualRefresh] = useState('');
  const [manualRegion, setManualRegion] = useState<'cn' | 'en'>('cn');
  const [manualNote, setManualNote] = useState('');
  const [submittingManual, setSubmittingManual] = useState(false);

  // 编辑弹窗 & 删除确认
  const [editing, setEditing] = useState<MiniMaxAccountView | null>(null);
  const [editName, setEditName] = useState('');
  const [editNote, setEditNote] = useState('');
  const [deleting, setDeleting] = useState<MiniMaxAccountView | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      setAccounts(await api.minimax.accountsList());
    } catch (e) {
      pushToast('error', `加载账号列表失败：${String(e)}`);
    } finally {
      setLoading(false);
    }
  }, [pushToast]);

  useEffect(() => {
    void load();
  }, [load]);

  const stopPolling = useCallback(() => {
    if (pollTimerRef.current != null) {
      window.clearTimeout(pollTimerRef.current);
      pollTimerRef.current = null;
    }
  }, []);

  useEffect(() => stopPolling, [stopPolling]);

  const closeOAuthModal = () => {
    stopPolling();
    setShowOAuth(false);
    setOAuthSession(null);
    setOAuthStatusText('');
  };

  const openUrl = async (url: string) => {
    try {
      await shellOpen(url);
    } catch {
      window.open(url, '_blank');
    }
  };

  const schedulePoll = useCallback(
    (state: string, intervalSec: number) => {
      stopPolling();
      pollTimerRef.current = window.setTimeout(async () => {
        try {
          const res = await api.minimax.oauthPoll(state);
          if (res.status === 'done') {
            stopPolling();
            pushToast('success', `MiniMax 账号登录成功：${res.account?.name ?? ''}`);
            setShowOAuth(false);
            setOAuthSession(null);
            setOAuthStatusText('');
            await load();
            return;
          }
          if (res.status === 'pending') {
            setOAuthStatusText(res.message || '等待浏览器完成授权…');
            schedulePoll(state, Math.max(2, res.interval || intervalSec));
            return;
          }
          stopPolling();
          setOAuthStatusText(res.message || `登录结束（${res.status}）`);
          pushToast('error', res.message || `登录失败：${res.status}`);
        } catch (e) {
          stopPolling();
          setOAuthStatusText(`轮询异常：${String(e)}`);
        }
      }, Math.max(2, intervalSec) * 1000);
    },
    [load, pushToast, stopPolling],
  );

  const startOAuth = async () => {
    stopPolling();
    setOAuthStarting(true);
    setOAuthStatusText('正在申请设备授权码…');
    try {
      const session = await api.minimax.oauthStart(oauthRegion);
      setOAuthSession(session);
      setOAuthStatusText('已打开授权页，请在浏览器中确认登录…');
      await openUrl(session.auth_url);
      schedulePoll(session.state, session.interval || 5);
    } catch (e) {
      setOAuthStatusText(`申请设备码失败：${String(e)}`);
      pushToast('error', `申请设备码失败：${String(e)}`);
    } finally {
      setOAuthStarting(false);
    }
  };

  const handleManualAdd = async () => {
    if (!manualToken.trim()) {
      pushToast('warn', '请填写 access_token');
      return;
    }
    setSubmittingManual(true);
    try {
      const acc = await api.minimax.accountAddManual({
        name: manualName.trim() || 'MiniMax 账号',
        accessToken: manualToken.trim(),
        region: manualRegion,
        refreshToken: manualRefresh.trim() || null,
        note: manualNote.trim() || null,
      });
      pushToast('success', `已添加账号：${acc.name}`);
      setShowManual(false);
      setManualName('');
      setManualToken('');
      setManualRefresh('');
      setManualNote('');
      await load();
    } catch (e) {
      pushToast('error', `添加失败：${String(e)}`);
    } finally {
      setSubmittingManual(false);
    }
  };

  const toggleEnabled = async (acc: MiniMaxAccountView) => {
    setBusyId(acc.id);
    try {
      await api.minimax.accountUpdate({ id: acc.id, enabled: !acc.enabled });
      await load();
    } catch (e) {
      pushToast('error', `更新状态失败：${String(e)}`);
    } finally {
      setBusyId(null);
    }
  };

  const refreshToken = async (acc: MiniMaxAccountView) => {
    setBusyId(acc.id);
    try {
      await api.minimax.accountRefreshToken(acc.id);
      pushToast('success', `已刷新 ${acc.name} 的 Token`);
      await load();
    } catch (e) {
      pushToast('error', `刷新 Token 失败：${String(e)}`);
    } finally {
      setBusyId(null);
    }
  };

  const refreshOneCredits = async (acc: MiniMaxAccountView) => {
    setBusyId(acc.id);
    try {
      const res = await api.minimax.creditsFetch(acc.id);
      const item = res[0];
      if (item?.error) {
        pushToast('warn', `${acc.name} 查询积分异常：${item.error}`);
      } else if (item) {
        pushToast('success', `${acc.name} 剩余积分：${item.remaining}`);
      }
      await load();
    } catch (e) {
      pushToast('error', `查询积分失败：${String(e)}`);
    } finally {
      setBusyId(null);
    }
  };

  const saveEdit = async () => {
    if (!editing) return;
    setBusyId(editing.id);
    try {
      await api.minimax.accountUpdate({
        id: editing.id,
        name: editName.trim() || editing.name,
        note: editNote.trim(),
      });
      setEditing(null);
      pushToast('success', '账号信息已保存');
      await load();
    } catch (e) {
      pushToast('error', `保存失败：${String(e)}`);
    } finally {
      setBusyId(null);
    }
  };

  const confirmDelete = async () => {
    if (!deleting) return;
    setBusyId(deleting.id);
    try {
      await api.minimax.accountRemove(deleting.id);
      setDeleting(null);
      pushToast('success', '账号已移除');
      await load();
    } catch (e) {
      pushToast('error', `删除失败：${String(e)}`);
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div className="space-y-5">
      <PageHeader
        title="MiniMax Code 账号管理"
        desc="凭证经系统 Vault 加密保存；推荐使用 OAuth2 设备码登录以支持自动续期"
        actions={
          <>
            <button className="btn-outline" onClick={() => setShowManual(true)}>
              <KeyRound size={15} /> 手动导入 Token
            </button>
            <button className="btn-primary" onClick={() => setShowOAuth(true)}>
              <Plus size={15} /> 设备码 OAuth 登录
            </button>
          </>
        }
      />

      {!loading && accounts.length === 0 ? (
        <EmptyState
          icon={<Zap size={28} />}
          title="还没有 MiniMax Code 账号"
          hint="点击右上角「设备码 OAuth 登录」在浏览器授权即可自动入池，或手工导入 access_token。"
        >
          <button className="btn-primary mt-3" onClick={() => setShowOAuth(true)}>
            <Plus size={15} /> 立即 OAuth 登录
          </button>
        </EmptyState>
      ) : (
        <div className="overflow-x-auto rounded-xl border border-slate-200 bg-white dark:border-zinc-800 dark:bg-zinc-900/60">
          <table className="w-full text-left text-sm">
            <thead className="border-b border-slate-100 text-xs text-slate-500 dark:border-zinc-800 dark:text-zinc-400">
              <tr>
                <th className="px-4 py-3 font-medium">名称 / 标识</th>
                <th className="px-4 py-3 font-medium">区域</th>
                <th className="px-4 py-3 font-medium">凭证与续期</th>
                <th className="px-4 py-3 font-medium">剩余积分</th>
                <th className="px-4 py-3 font-medium">状态</th>
                <th className="px-4 py-3 text-right font-medium">操作</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100 dark:divide-zinc-800">
              {accounts.map((acc) => {
                const isBusy = busyId === acc.id;
                return (
                  <tr key={acc.id} className="hover:bg-slate-50/70 dark:hover:bg-zinc-800/40">
                    <td className="px-4 py-3">
                      <div className="font-medium text-slate-800 dark:text-zinc-100">{acc.name}</div>
                      <div className="text-xs text-slate-400 dark:text-zinc-500">
                        {acc.account || acc.account_id || acc.id}
                        {acc.note ? ` · ${acc.note}` : ''}
                      </div>
                    </td>
                    <td className="px-4 py-3">
                      <Badge tone={acc.region === 'en' ? 'blue' : 'slate'}>
                        {acc.region.toUpperCase()}
                      </Badge>
                    </td>
                    <td className="px-4 py-3 text-xs">
                      <div className="flex items-center gap-1.5">
                        <Badge tone={acc.has_refresh_token ? 'green' : 'amber'}>
                          {acc.has_refresh_token ? '可自动续期' : '仅 Access Token'}
                        </Badge>
                        <span className="text-slate-400">剩余 {fmtExpire(acc.expires_at)}</span>
                      </div>
                      {acc.real_user_id && (
                        <div className="mt-0.5 font-mono text-[11px] text-slate-400">
                          UID: {acc.real_user_id}
                        </div>
                      )}
                    </td>
                    <td className="px-4 py-3 font-mono text-slate-700 dark:text-zinc-200">
                      {acc.credits_remaining != null ? acc.credits_remaining : '—'}
                    </td>
                    <td className="px-4 py-3">
                      <button
                        onClick={() => void toggleEnabled(acc)}
                        disabled={isBusy}
                        className="cursor-pointer"
                        title="点击切换启用/停用"
                      >
                        <Badge tone={acc.enabled ? 'green' : 'slate'}>
                          {acc.enabled ? '启用' : '停用'}
                        </Badge>
                      </button>
                    </td>
                    <td className="px-4 py-3 text-right">
                      <div className="inline-flex items-center gap-1">
                        <button
                          className="btn-outline px-2 py-1 text-xs"
                          onClick={() => void refreshOneCredits(acc)}
                          disabled={isBusy}
                          title="查询实时积分"
                        >
                          <Coins size={13} />
                        </button>
                        {acc.has_refresh_token && (
                          <button
                            className="btn-outline px-2 py-1 text-xs"
                            onClick={() => void refreshToken(acc)}
                            disabled={isBusy}
                            title="刷新 Token"
                          >
                            <RefreshCw size={13} className={isBusy ? 'animate-spin' : ''} />
                          </button>
                        )}
                        <button
                          className="btn-outline px-2 py-1 text-xs"
                          onClick={() => {
                            setEditing(acc);
                            setEditName(acc.name);
                            setEditNote(acc.note);
                          }}
                          disabled={isBusy}
                          title="编辑"
                        >
                          <Pencil size={13} />
                        </button>
                        <button
                          className="btn-outline px-2 py-1 text-xs text-rose-600 hover:bg-rose-50 dark:text-rose-400 dark:hover:bg-rose-500/10"
                          onClick={() => setDeleting(acc)}
                          disabled={isBusy}
                          title="删除"
                        >
                          <Trash2 size={13} />
                        </button>
                      </div>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}

      {/* OAuth2 设备码登录弹窗 */}
      <Modal
        open={showOAuth}
        onClose={closeOAuthModal}
        title="MiniMax Code 设备码 OAuth 登录"
        footer={
          <>
            <button className="btn-outline" onClick={closeOAuthModal}>
              关闭
            </button>
            <button
              className="btn-primary"
              onClick={() => void startOAuth()}
              disabled={oauthStarting}
            >
              {oauthStarting ? <Loader2 size={14} className="animate-spin" /> : <Zap size={14} />}
              {oauthSession ? '重新申请设备码' : '开始授权'}
            </button>
          </>
        }
      >
        <div className="space-y-4 text-sm">
          <div>
            <label className="mb-1.5 block text-xs font-medium text-slate-600 dark:text-zinc-300">
              账号站点区域
            </label>
            <div className="flex gap-2">
              {(['cn', 'en'] as const).map((r) => (
                <button
                  key={r}
                  type="button"
                  onClick={() => setOAuthRegion(r)}
                  className={
                    oauthRegion === r
                      ? 'rounded-lg border border-brand-500 bg-brand-50 px-3 py-1.5 text-xs font-semibold text-brand-700 dark:bg-brand-500/15 dark:text-brand-300'
                      : 'rounded-lg border border-slate-200 px-3 py-1.5 text-xs text-slate-600 dark:border-zinc-700 dark:text-zinc-300'
                  }
                >
                  {r === 'cn' ? '国内站（account.minimax.cn）' : '国际站（account.minimax.io）'}
                </button>
              ))}
            </div>
          </div>

          {oauthSession && (
            <div className="space-y-2 rounded-lg border border-slate-200 bg-slate-50 p-3 dark:border-zinc-700 dark:bg-zinc-900">
              <div className="flex items-center justify-between">
                <span className="text-xs text-slate-500">设备验证码（User Code）</span>
                <button
                  className="inline-flex items-center gap-1 text-xs text-brand-600 hover:underline dark:text-brand-400"
                  onClick={() => {
                    void navigator.clipboard.writeText(oauthSession.user_code);
                    pushToast('info', '已复制验证码');
                  }}
                >
                  <Copy size={12} /> 复制
                </button>
              </div>
              <div className="font-mono text-lg font-bold tracking-widest text-slate-900 dark:text-zinc-100">
                {oauthSession.user_code}
              </div>
              <button
                className="btn-outline w-full justify-center text-xs"
                onClick={() => void openUrl(oauthSession.auth_url)}
              >
                <ExternalLink size={13} /> 重新打开浏览器授权页
              </button>
            </div>
          )}

          {oauthStatusText && (
            <div className="flex items-center gap-2 text-xs text-slate-600 dark:text-zinc-300">
              {oauthSession ? (
                <Loader2 size={14} className="animate-spin text-brand-500" />
              ) : (
                <CheckCircle2 size={14} className="text-emerald-500" />
              )}
              <span>{oauthStatusText}</span>
            </div>
          )}
        </div>
      </Modal>

      {/* 手动导入 Token 弹窗 */}
      <Modal
        open={showManual}
        onClose={() => setShowManual(false)}
        title="手动导入 MiniMax Code Token"
        footer={
          <>
            <button className="btn-outline" onClick={() => setShowManual(false)}>
              取消
            </button>
            <button
              className="btn-primary"
              onClick={() => void handleManualAdd()}
              disabled={submittingManual}
            >
              {submittingManual ? '保存中…' : '导入账号'}
            </button>
          </>
        }
      >
        <div className="space-y-3 text-sm">
          <div>
            <label className="mb-1 block text-xs font-medium text-slate-600 dark:text-zinc-300">
              账号名称
            </label>
            <input
              className="input w-full"
              placeholder="例如：MiniMax 主号"
              value={manualName}
              onChange={(e) => setManualName(e.target.value)}
            />
          </div>
          <div>
            <label className="mb-1 block text-xs font-medium text-slate-600 dark:text-zinc-300">
              站点区域
            </label>
            <select
              className="input w-full"
              value={manualRegion}
              onChange={(e) => setManualRegion(e.target.value as 'cn' | 'en')}
            >
              <option value="cn">国内站（cn）</option>
              <option value="en">国际站（en）</option>
            </select>
          </div>
          <div>
            <label className="mb-1 block text-xs font-medium text-slate-600 dark:text-zinc-300">
              Access Token（必填）
            </label>
            <textarea
              className="input h-20 w-full font-mono text-xs"
              placeholder="粘贴 Bearer access_token"
              value={manualToken}
              onChange={(e) => setManualToken(e.target.value)}
            />
          </div>
          <div>
            <label className="mb-1 block text-xs font-medium text-slate-600 dark:text-zinc-300">
              Refresh Token（可选，填了可自动续期）
            </label>
            <input
              className="input w-full font-mono text-xs"
              placeholder="可选"
              value={manualRefresh}
              onChange={(e) => setManualRefresh(e.target.value)}
            />
          </div>
          <div>
            <label className="mb-1 block text-xs font-medium text-slate-600 dark:text-zinc-300">
              备注
            </label>
            <input
              className="input w-full"
              placeholder="可选"
              value={manualNote}
              onChange={(e) => setManualNote(e.target.value)}
            />
          </div>
        </div>
      </Modal>

      {/* 编辑弹窗 */}
      <Modal
        open={Boolean(editing)}
        onClose={() => setEditing(null)}
        title="编辑 MiniMax 账号"
        footer={
          <>
            <button className="btn-outline" onClick={() => setEditing(null)}>
              取消
            </button>
            <button className="btn-primary" onClick={() => void saveEdit()}>
              保存
            </button>
          </>
        }
      >
        <div className="space-y-3 text-sm">
          <div>
            <label className="mb-1 block text-xs font-medium text-slate-600 dark:text-zinc-300">
              名称
            </label>
            <input
              className="input w-full"
              value={editName}
              onChange={(e) => setEditName(e.target.value)}
            />
          </div>
          <div>
            <label className="mb-1 block text-xs font-medium text-slate-600 dark:text-zinc-300">
              备注
            </label>
            <input
              className="input w-full"
              value={editNote}
              onChange={(e) => setEditNote(e.target.value)}
            />
          </div>
        </div>
      </Modal>

      {/* 删除确认弹窗 */}
      <Modal
        open={Boolean(deleting)}
        onClose={() => setDeleting(null)}
        title="确认移除账号"
        footer={
          <>
            <button className="btn-outline" onClick={() => setDeleting(null)}>
              取消
            </button>
            <button className="btn-danger" onClick={() => void confirmDelete()}>
              确认删除
            </button>
          </>
        }
      >
        <p className="text-sm text-slate-600 dark:text-zinc-300">
          确认从 MiniMax 账号池中移除「{deleting?.name}」并清除其 Vault 凭证？
        </p>
      </Modal>
    </div>
  );
}
