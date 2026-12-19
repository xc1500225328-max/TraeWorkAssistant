//! F-81：流式执行期跨池移交。仅池内轮换耗尽且未发业务帧时进入。
//! 候选链由调度一次生成，每次只传剩余后缀。guard 随流移交，下一池取号时
//! 重绑账号，链耗尽时 Drop 释放。Responses 支持 Buddy 两档与 Trae，Custom 组内自冗余。

use super::dispatch::{PoolCandidate, TargetPool};
use super::routes::Protocol;

/// 跨池移交落 [SCHED] 行（逐请求口径，对齐落池日志先例）。
/// 在移交发起点调用（目标池执行前）；若目标池执行仍耗尽，该 [SCHED] 行不撤销，
/// 后续结果见落池日志
fn log_cross_pool(
    state: &std::sync::Arc<super::ApiSharedState>,
    from: &str,
    to: &PoolCandidate,
) {
    state.logger.log_sched_event(&format!(
        "cross_pool_retry: from={} to={} model={}（池内耗尽移交发起）",
        from,
        to.pool.as_str(),
        to.model,
    ));
}

/// 保留协议转换后、各池注入前的内部请求。Anthropic 的 thinking 在转换时
/// 会丢失，显式档位须从入口单独携带。Bytes 共享原文，换池时只重建当前池体。
#[derive(Clone)]
pub(super) struct StreamBody {
    original: bytes::Bytes,
    pub(super) current: bytes::Bytes,
    requested_model: String,
    explicit_effort: Option<String>,
}

impl StreamBody {
    pub(super) fn new(body: Vec<u8>, model: &str, explicit_effort: Option<String>) -> Self {
        let original = bytes::Bytes::from(body);
        Self {
            current: original.clone(),
            original,
            requested_model: model.to_owned(),
            explicit_effort,
        }
    }

    pub(super) fn for_pool(
        &self,
        state: &super::ApiSharedState,
        cand: &PoolCandidate,
    ) -> Self {
        let current = match cand.pool {
            TargetPool::Buddy | TargetPool::BuddyAi => {
                let hint = super::routes::effective_effort_hint(
                    state, cand.effort_hint.clone(), self.explicit_effort.is_some(),
                );
                if hint.is_some() {
                    super::wb_model_route::inject_effort_hint(&self.original, &hint).into()
                } else {
                    self.original.clone()
                }
            }
            TargetPool::Trae => super::routes::prepare_trae_body(
                state, &self.original, &self.requested_model, self.explicit_effort.clone(), cand,
            ),
            _ => self.original.clone(),
        };
        Self { current, ..self.clone() }
    }
}

/// 跳过不支持当前协议的候选，返回目标和严格缩短的剩余链。
fn next_candidate(
    next: &[PoolCandidate],
    proto: Protocol,
) -> Option<(&PoolCandidate, &[PoolCandidate])> {
    next.iter().enumerate().find_map(|(i, cand)| {
        let supported = match proto {
            Protocol::Responses => cand.pool.supports_responses(),
            _ => cand.pool != TargetPool::Custom,
        };
        supported.then(|| (cand, &next[i + 1..]))
    })
}

/// true 表示目标池已接管终态记账和发帧，发起方必须立即返回。
#[allow(clippy::too_many_arguments)]
pub(super) fn continue_stream_on_next_pool(
    shared: &std::sync::Arc<super::ApiSharedState>,
    from: &str,
    next: &[PoolCandidate],
    request: &StreamBody,
    proto: Protocol,
    key_id: &str,
    chat_id: &str,
    tx: &tokio::sync::mpsc::Sender<Result<bytes::Bytes, std::io::Error>>,
    guard: super::InflightGuard,
    encoded: &std::collections::HashSet<String>,
    start_ts: std::time::Instant,
) -> bool {
    let Some((cand, rest)) = next_candidate(next, proto) else {
        return false;
    };
    if tx.is_closed() {
        return false;
    }
    let body = request.for_pool(shared, cand);
    if tx.is_closed() {
        return false;
    }
    log_cross_pool(shared, from, cand);
    match cand.pool {
        TargetPool::Buddy | TargetPool::BuddyAi => {
            let view = super::wb_route::WbView::new(shared.clone(), cand.pool == TargetPool::BuddyAi);
            super::wb_route::run_wb_stream(
                &view, &body, &cand.model, proto, key_id, chat_id, tx, start_ts, guard, encoded, rest,
            );
        }
        TargetPool::Trae => super::routes::run_trae_stream(
            shared, &body, &cand.model, proto, key_id, chat_id, tx, start_ts, guard, encoded, rest,
        ),
        TargetPool::Qoder => super::qoder_route::run_qoder_stream(
            shared, &body, &cand.model, proto, key_id, chat_id, tx, start_ts, guard, encoded, rest,
        ),
        TargetPool::CodeArts => super::codearts_route::run_codearts_stream(
            shared, &body, &cand.model, proto, key_id, chat_id, tx, start_ts, guard, encoded, rest,
        ),
        TargetPool::Custom => unreachable!("Custom 不参与跨池移交"),
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(pool: TargetPool) -> PoolCandidate {
        PoolCandidate {
            pool,
            model: "glm-5.3".into(),
            effort_hint: None,
            max_mode_hint: false,
        }
    }

    #[test]
    fn responses_hands_off_from_trae_to_both_buddy_pools() {
        use TargetPool::*;
        let chain = [Trae, Custom, Qoder, CodeArts, BuddyAi, Buddy].map(candidate);
        let (target, rest) = next_candidate(&chain, Protocol::Responses).unwrap();
        assert_eq!(target.pool, Trae);
        let (target, rest) = next_candidate(rest, Protocol::Responses).unwrap();
        assert_eq!(target.pool, BuddyAi);
        let (target, rest) = next_candidate(rest, Protocol::Responses).unwrap();
        assert_eq!(target.pool, Buddy);
        assert!(rest.is_empty());
    }

    #[test]
    fn responses_hands_off_to_trae_skipping_unsupported_pools() {
        use TargetPool::*;
        let chain = [Custom, Qoder, CodeArts, Trae].map(candidate);
        assert!(next_candidate(&chain[..3], Protocol::Responses).is_none());
        let (target, rest) = next_candidate(&chain, Protocol::Responses).unwrap();
        assert_eq!(target.pool, Trae);
        assert!(rest.is_empty());
    }

    #[test]
    fn handoff_consumes_each_candidate_once() {
        use TargetPool::*;
        let chain = [Buddy, Custom, Trae, Qoder, CodeArts].map(candidate);
        for proto in [Protocol::OpenAi, Protocol::Anthropic, Protocol::OpenAiText] {
            let mut next = chain.as_slice();
            for (pool, remaining) in [(Buddy, 4), (Trae, 2), (Qoder, 1), (CodeArts, 0)] {
                let (target, rest) = next_candidate(next, proto).unwrap();
                assert_eq!(target.pool, pool);
                assert_eq!(rest.len(), remaining);
                next = rest;
            }
            assert!(next_candidate(next, proto).is_none());
        }
    }
}
