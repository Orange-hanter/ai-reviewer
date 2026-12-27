/**
 * Handshake ревью-MCP без pipeline.mjs (RFC 10).
 * tools/call уходит в lib/review-mcp.mjs.
 *
 * Логика — Rust (rust/src/review_mcp.rs); `*Js` — копия для запуска без бинаря (RFC 20),
 * сверка — rust/parity/review-mcp.parity.mjs.
 */
import { extraEnabled, listedTools } from './review-mcp-tools.mjs';
import { rustModule } from './rust-bin.mjs';

export const runReviewMcpRust = rustModule('review_mcp');

export function handleReviewMcpHandshake(request, extra = {}) {
  if (request?.method === 'tools/call') return undefined; // аргументы вызова могут быть большими
  const answer = runReviewMcpRust('handshake', {
    request: { id: request?.id, method: request?.method, params: { protocolVersion: request?.params?.protocolVersion } },
    extra: extraEnabled(extra),
  });
  if (!answer) return handleReviewMcpHandshakeJs(request, extra);
  return answer.handled ? answer.response : undefined;
}

function handleReviewMcpHandshakeJs(request, extra) {
  const id = request?.id ?? null;
  if (request?.method === 'initialize') {
    return {
      jsonrpc: '2.0',
      id,
      result: {
        protocolVersion: request.params?.protocolVersion || '2025-06-18',
        capabilities: { tools: {}, logging: {} },
        serverInfo: { name: 'ai-reviewer', version: '1.0.0' },
      },
    };
  }
  if (request?.method === 'notifications/initialized') return null;
  if (request?.method === 'ping') return { jsonrpc: '2.0', id, result: {} };
  if (request?.method === 'tools/list') {
    return { jsonrpc: '2.0', id, result: { tools: listedTools(extra) } };
  }
  if (request?.method === 'resources/list') {
    return { jsonrpc: '2.0', id, result: { resources: [] } };
  }
  if (request?.method === 'prompts/list') {
    return { jsonrpc: '2.0', id, result: { prompts: [] } };
  }
  if (request?.method === 'logging/setLevel') {
    return { jsonrpc: '2.0', id, result: {} };
  }
  return undefined;
}
