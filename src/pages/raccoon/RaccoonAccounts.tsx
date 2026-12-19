import { useCallback, useEffect, useState } from 'react';
import {
  Activity,
  Coins,
  KeyRound,
  PawPrint,
  Pencil,
  Trash2,
} from 'lucide-react';
import PageHeader from '../../components/PageHeader';
import { Badge, EmptyState, Modal } from '../../components/ui';
import { api } from '../../lib/tauri';
import { useAppStore } from '../../store';
import type { RaccoonAccountView } from '../../types';

function fmtExpireDays(ts: number): string {
  if (!ts || ts <= 0) return '未知';
  const diff = ts - Math.floor(Date.now() / 1000);
  if (diff <= 0) return '已过期';
  const days = Math.floor(diff / 86400);
  const hours = Math.floor((diff % 86400) / 3600);
  return days > 0 ? `${days}天 ${hours}h` : `${hours}h`;
}

export default function RaccoonAccounts() {
  const pushToast = useAppStore((s) => s.pushToast);
  const [accounts, setAccounts] = useState<RaccoonAccountView[]>([]);
  const [loading, setLoading] = useState(true);
  const [busyId, setBusyId] = useState<string | null>(null);

  // 导入弹窗
  const [showImport, setShowImport] = useState(false);
  const [rawInput, setRawInput] = useState('');
  const [importName, setImportName] = useState('');
  const [importNote, setImportNote] = useState('');
  const [importing, setImporting] = useState(false);

  // 编辑 / 删除弹窗
  const [editing, setEditing] = useState<RaccoonAccountView | null>(null);
  const [editName, setEditName] = useState('');
  const [editNote, setEditNote] = useState('');
  const [deleting, setDeleting] = useState<RaccoonAccountView | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      setAccounts(await api.raccoon.accountsList());
    } catch (e) {
      pushToast('error', `加载小浣熊账号失败：${String(e)}`);
    } finally {
      setLoading(false);
    }
  }, [pushToast]);

  useEffect(() => {
    void load();
  }, [load]);

  const handleImport = async () => {
    if (!rawInput.trim()) {
      pushToast('warn', '请粘贴 xhx_token、JSON 或完整浏览器 Cookie');
      return;
    }
    setImporting(true);
    try {
      const acc = await api.raccoon.accountImport({
        raw: rawInput.trim(),
        name: importName.trim() || null,
        note: importNote.trim() || null,
      });
      pushToast('success', `已导入小浣熊账号：${acc.name}`);
      setShowImport(false);
      setRawInput('');
      setImportName('');
      setImportNote('');
      await load();
    } catch (e) {
      pushToast('error', `导入失败：${String(e)}`);
    } finally {
      setImporting(false);
    }
  };

  const toggleEnabled = async (acc: RaccoonAccountView) => {
    setBusyId(acc.id);
    try {
      await api.raccoon.accountUpdate({ id: acc.id, enabled: !acc.enabled });
      await load();
    } catch (e) {
      pushToast('error', `切换状态失败：${String(e)}`);
    } finally {
      setBusyId(null);
    }
  };

  const runHeartbeat = async (acc: RaccoonAccountView) => {
    setBusyId(acc.id);
    try {
      const res = await api.raccoon.accountHeartbeat(acc.id);
      pushToast(res.needs_relogin ? 'warn' : 'success', `${acc.name}：${res.message}`);
      await load();
    } catch (e) {
      pushToast('error', `设备保活/绑定失败：${String(e)}`);
    } finally {
      setBusyId(null);
    }
  };

  const fetchOneCredits = async (acc: RaccoonAccountView) => {
    setBusyId(acc.id);
    try {
      const res = await api.raccoon.creditsFetch(acc.id);
      const item = res[0];
      if (item?.error) {
        pushToast('warn', `${acc.name} 积分查询异常：${item.error}`);
      } else if (item) {
        pushToast('success', `${acc.name} 可用积分：${item.remaining}`);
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
      await api.raccoon.accountUpdate({
        id: editing.id,
        name: editName.trim() || editing.name,
        note: editNote.trim(),
      });
      setEditing(null);
      pushToast('success', '账号信息已更新');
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
      await api.raccoon.accountRemove(deleting.id);
      setDeleting(null);
      pushToast('success', '已移除小浣熊账号');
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
        title="小浣熊账号管理"
        desc="支持直接粘贴纯 JWT（eyJ...）、JSON 对象或整段浏览器 Cookie（含 xhx_token），凭据经 Vault 加密落盘"
        actions={
          <button className="btn-primary" onClick={() => setShowImport(true)}>
            <KeyRound size={15} /> 导入 Token / Cookie
          </button>
        }
      />

      {!loading && accounts.length === 0 ? (
        <EmptyState
          icon={<PawPrint size={28} />}
          title="还没有小浣熊账号"
          hint="在浏览器登录 xiaohuanxiong.com 后，从 DevTools 复制 xhx_token 或整段 Cookie 粘贴导入即可。"
        >
          <button className="btn-primary mt-3" onClick={() => setShowImport(true)}>
            <KeyRound size={15} /> 立即导入
          </button>
        </EmptyState>
      ) : (
        <div className="overflow-x-auto rounded-xl border border-slate-200 bg-white dark:border-zinc-800 dark:bg-zinc-900/60">
          <table className="w-full text-left text-sm">
            <thead className="border-b border-slate-100 text-xs text-slate-500 dark:border-zinc-800 dark:text-zinc-400">
              <tr>
                <th className="px-4 py-3 font-medium">名称 / UID</th>
                <th className="px-4 py-3 font-medium">JWT 有效期</th>
                <th className="px-4 py-3 font-medium">设备绑定（防风控）</th>
                <th className="px-4 py-3 font-medium">可用积分</th>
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
                        {acc.uid || acc.id}
                        {acc.note ? ` · ${acc.note}` : ''}
                      </div>
                    </td>
                    <td className="px-4 py-3 font-mono text-xs text-slate-600 dark:text-zinc-300">
                      {fmtExpireDays(acc.expires_at)}
                    </td>
                    <td className="px-4 py-3 text-xs">
                      <div className="flex items-center gap-1.5">
                        {acc.needs_relogin ? (
                          <Badge tone="red">需网页重登</Badge>
                        ) : acc.trusted ? (
                          <Badge tone="green">可信已绑定</Badge>
                        ) : acc.device_bind_state === 'unbound' ? (
                          <Badge tone="amber">未绑定（点心跳自动绑）</Badge>
                        ) : (
                          <Badge tone="slate">{acc.device_bind_state || '待检测'}</Badge>
                        )}
                      </div>
                      <div className="mt-0.5 font-mono text-[10px] text-slate-400">
                        {acc.device_id.slice(0, 22)}…
                      </div>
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
                          onClick={() => void runHeartbeat(acc)}
                          disabled={isBusy}
                          title="检测设备状态 / 首次安全绑定 / 发送心跳"
                        >
                          <Activity size={13} />
                        </button>
                        <button
                          className="btn-outline px-2 py-1 text-xs"
                          onClick={() => void fetchOneCredits(acc)}
                          disabled={isBusy}
                          title="查询可用积分"
                        >
                          <Coins size={13} />
                        </button>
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

      {/* 导入弹窗 */}
      <Modal
        open={showImport}
        onClose={() => setShowImport(false)}
        title="导入小浣熊 Token / Cookie"
        footer={
          <>
            <button className="btn-outline" onClick={() => setShowImport(false)}>
              取消
            </button>
            <button
              className="btn-primary"
              onClick={() => void handleImport()}
              disabled={importing}
            >
              {importing ? '导入中…' : '解析并导入'}
            </button>
          </>
        }
      >
        <div className="space-y-3 text-sm">
          <div>
            <label className="mb-1 block text-xs font-medium text-slate-600 dark:text-zinc-300">
              xhx_token / JSON / 整段 Cookie（必填）
            </label>
            <textarea
              className="input h-28 w-full font-mono text-xs"
              placeholder='支持：eyJ... 或 {"access_token":"eyJ..."} 或 xhx_token=eyJ...; user_id=...'
              value={rawInput}
              onChange={(e) => setRawInput(e.target.value)}
            />
          </div>
          <div>
            <label className="mb-1 block text-xs font-medium text-slate-600 dark:text-zinc-300">
              自定义名称（可选，留空按 JWT 昵称/UID 生成）
            </label>
            <input
              className="input w-full"
              placeholder="例如：小浣熊 1 号"
              value={importName}
              onChange={(e) => setImportName(e.target.value)}
            />
          </div>
          <div>
            <label className="mb-1 block text-xs font-medium text-slate-600 dark:text-zinc-300">
              备注
            </label>
            <input
              className="input w-full"
              placeholder="可选"
              value={importNote}
              onChange={(e) => setImportNote(e.target.value)}
            />
          </div>
        </div>
      </Modal>

      {/* 编辑弹窗 */}
      <Modal
        open={Boolean(editing)}
        onClose={() => setEditing(null)}
        title="编辑小浣熊账号"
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
        title="确认移除小浣熊账号"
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
          确认移除小浣熊账号「{deleting?.name}」并清除其 Vault 凭据？
        </p>
      </Modal>
    </div>
  );
}
