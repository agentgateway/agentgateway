import { useQuery } from '@tanstack/react-query';
import { Button, Input } from 'antd';
import { EyeOff, Play, RefreshCw } from 'lucide-react';
import { useEffect, useState } from 'react';

import { ApiError } from '@/api/base';
import { analyticsSummary, searchLogs } from '@/api/logsApi';
import { sendMcpJsonRpc } from '@/api/playgroundApi';
import { CopyButton } from '@/components/CopyButton';
import { Field, formatNumber, formatRelativeTime, JsonBlock } from '@/components/Primitives';
import { extractMcpTools, initializeMcpSession, type McpTool, nextRpcId } from '@/mcp';
import { docsUrl } from '@/quickstart/flows';
import type { QuickstartState } from '@/quickstart/state';
import { updateQuickstart } from '@/quickstart/store';
import type { QuickstartGateway } from '@/quickstart/useQuickstartGateway';

export function CodeBlock(props: { title: string; code: string }) {
	return (
		<div className="qs-code">
			<div className="qs-code-head">
				<span>{props.title}</span>
				<CopyButton value={props.code} layout="icon" />
			</div>
			<pre>{props.code}</pre>
		</div>
	);
}

// region Client

export function ClientPanel(props: { gateway: QuickstartGateway }) {
	const { gateway } = props;
	const base = `${gateway.llmEndpoint.baseUrl.replace(/\/$/, '')}/v1`;
	const key = gateway.chatKey ?? 'any-value';
	return (
		<div className="qs-stack">
			<CodeBlock title="Base URL" code={base} />
			<CodeBlock
				title="OpenAI SDKs and agents"
				code={`export OPENAI_BASE_URL=${base}\nexport OPENAI_API_KEY=${key}`}
			/>
			<CodeBlock
				title="curl"
				code={[
					`curl ${base}/chat/completions \\`,
					"  -H 'Content-Type: application/json' \\",
					`  -H 'Authorization: Bearer ${key}' \\`,
					`  -d '{"model": "${gateway.chatModel}", "messages": [{"role": "user", "content": "Hello!"}]}'`
				].join('\n')}
			/>
		</div>
	);
}

// region Logs

export function LogsPanel() {
	const logs = useQuery({
		queryKey: ['quickstart', 'logs'],
		queryFn: () => searchLogs({ limit: 5 }),
		refetchInterval: 5_000,
		retry: false
	});
	const summary = useQuery({
		queryKey: ['quickstart', 'summary'],
		queryFn: () => {
			const to = new Date();
			return analyticsSummary({
				timeRange: { from: new Date(to.getTime() - 3_600_000).toISOString(), to: to.toISOString() }
			});
		},
		refetchInterval: 5_000,
		retry: false
	});
	const storeOff =
		logs.error instanceof ApiError &&
		(logs.error.status === 503 || /STORE_DISABLED|disabled/i.test(logs.error.message));
	if (storeOff) {
		return (
			<div className="qs-notice">
				<p>Request logs are off. Set config.logging.database.url to keep them.</p>
				<a
					href={docsUrl('documentation/observability/access-logs/view/')}
					target="_blank"
					rel="noreferrer"
				>
					View access logs docs
				</a>
			</div>
		);
	}
	const totals = summary.data?.groups.reduce(
		(sum, group) => ({
			requests: sum.requests + group.requests,
			tokens: sum.tokens + group.totalTokens,
			duration: sum.duration + group.durationMs
		}),
		{ requests: 0, tokens: 0, duration: 0 }
	);
	return (
		<div className="qs-stack">
			<div className="qs-tiles">
				<Tile label="Requests" value={totals ? formatNumber(totals.requests) : '–'} />
				<Tile label="Tokens" value={totals ? formatNumber(totals.tokens) : '–'} />
				<Tile
					label="Avg latency"
					value={totals?.requests ? `${Math.round(totals.duration / totals.requests)} ms` : '–'}
				/>
			</div>
			<h4 className="qs-subhead">Recent requests</h4>
			{logs.error ? <p className="qs-row-error">{logs.error.message}</p> : null}
			{logs.data && logs.data.logs.length === 0 ? (
				<p className="qs-placeholder">No requests yet. Send one in the previous step.</p>
			) : (
				<div className="qs-table-wrap">
					<table className="qs-table">
						<thead>
							<tr>
								<th>Time</th>
								<th>Status</th>
								<th>Model</th>
								<th>Tokens</th>
								<th>Duration</th>
								<th className="qs-wide-only">Provider</th>
							</tr>
						</thead>
						<tbody>
							{(logs.data?.logs ?? []).map(log => (
								<tr key={log.id}>
									<td>{formatRelativeTime(log.startedAt)}</td>
									<td>
										<span className={`qs-tag ${(log.httpStatus ?? 0) < 400 ? 'ok' : 'warn'}`}>
											{log.httpStatus ?? '–'}
										</span>
									</td>
									<td>{log.genAi.requestModel ?? '–'}</td>
									<td>{formatNumber(log.usage.totalTokens ?? 0)}</td>
									<td>{log.durationMs} ms</td>
									<td className="qs-wide-only">{log.genAi.providerName ?? '–'}</td>
								</tr>
							))}
						</tbody>
					</table>
				</div>
			)}
		</div>
	);
}

function Tile(props: { label: string; value: string }) {
	return (
		<div className="qs-tile">
			<span>{props.label}</span>
			<strong>{props.value}</strong>
		</div>
	);
}

// region MCP

async function listTools(baseUrl: string) {
	const sessionId = await initializeMcpSession(baseUrl, 'agentgateway-quickstart');
	const response = await sendMcpJsonRpc({
		baseUrl,
		sessionId,
		body: { jsonrpc: '2.0', id: nextRpcId(), method: 'tools/list', params: {} }
	});
	return { sessionId, tools: extractMcpTools(response.body) };
}

/** Tools the MCP endpoint serves now; `revision` refetches them after a config change. */
export function useMcpTools(gateway: QuickstartGateway, enabled: boolean) {
	const revision = JSON.stringify([
		gateway.mcpTargets.map(target => target.id),
		gateway.live('mcpAuthz')?.value ?? null,
		gateway.status('mcpCors')
	]);
	return useQuery({
		queryKey: ['quickstart', 'mcpTools', gateway.mcpEndpoint.baseUrl, revision],
		queryFn: () => listTools(gateway.mcpEndpoint.baseUrl),
		enabled,
		retry: 2,
		retryDelay: 500
	});
}

export function ToolsPanel(props: {
	gateway: QuickstartGateway;
	state: QuickstartState;
	enabled: boolean;
	onTools: (tools: McpTool[]) => void;
}) {
	const query = useMcpTools(props.gateway, props.enabled);
	const tools = query.data?.tools;
	const { onTools } = props;
	useEffect(() => {
		if (!tools) return;
		onTools(tools);
		updateQuickstart(current => ({
			...current,
			toolsSeen: [...new Set([...(current.toolsSeen ?? []), ...tools.map(tool => tool.name)])]
		}));
	}, [tools, onTools]);
	if (!props.enabled) {
		return <p className="qs-placeholder">Connect a server to see its tools.</p>;
	}
	const hidden = (props.state.toolsSeen ?? []).filter(
		name => tools && !tools.some(tool => tool.name === name)
	);
	return (
		<div className="qs-stack">
			<div className="qs-subhead-row">
				<h4 className="qs-subhead">Tools</h4>
				<Button
					size="small"
					type="text"
					icon={<RefreshCw size={14} />}
					loading={query.isFetching}
					onClick={() => void query.refetch()}
				>
					Refresh
				</Button>
			</div>
			{query.error ? <p className="qs-row-error">{query.error.message}</p> : null}
			{query.isLoading ? <p className="qs-placeholder">Loading tools</p> : null}
			<ul className="qs-tools">
				{(tools ?? []).map(tool => (
					<li key={tool.name}>
						<code>{tool.name}</code>
						<span>{tool.description}</span>
					</li>
				))}
				{hidden.map(name => (
					<li key={name} className="hidden-tool">
						<code>{name}</code>
						<span className="qs-tag neutral">
							<EyeOff size={12} /> Hidden
						</span>
					</li>
				))}
			</ul>
		</div>
	);
}

/** Example arguments from a tool's input schema; the demo echo tool says hello. */
function sampleArguments(schema: unknown): unknown {
	const node = (schema ?? {}) as { type?: string; properties?: Record<string, unknown> };
	if (node.type === 'object' || node.properties) {
		return Object.fromEntries(
			Object.entries(node.properties ?? {}).map(([key, value]) => [
				key,
				key === 'message' ? 'Hello' : key === 'id' ? '1' : sampleArguments(value)
			])
		);
	}
	if (node.type === 'number' || node.type === 'integer') return 1;
	if (node.type === 'boolean') return true;
	return '';
}

export function CallPanel(props: { gateway: QuickstartGateway; onCalled: () => void }) {
	const query = useMcpTools(props.gateway, true);
	const tools = query.data?.tools ?? [];
	const [toolName, setToolName] = useState('echo');
	const tool = tools.find(item => item.name === toolName) ?? tools[0];
	const [args, setArgs] = useState<string>();
	const [result, setResult] = useState<unknown>();
	const [error, setError] = useState<string>();
	const [running, setRunning] = useState(false);
	const argsText = args ?? JSON.stringify(sampleArguments(tool?.inputSchema), null, 2);
	const url = props.gateway.mcpEndpoint.baseUrl;

	async function run() {
		if (!tool || !query.data) return;
		setRunning(true);
		setError(undefined);
		try {
			const response = await sendMcpJsonRpc({
				baseUrl: url,
				sessionId: query.data.sessionId,
				body: {
					jsonrpc: '2.0',
					id: nextRpcId(),
					method: 'tools/call',
					params: { name: tool.name, arguments: JSON.parse(argsText || '{}') }
				}
			});
			const body = response.body as { result?: unknown; error?: { message?: string } };
			setResult(body?.result ?? body);
			if (body?.error) setError(body.error.message ?? 'The call failed.');
			else props.onCalled();
		} catch (err) {
			setError(err instanceof Error ? err.message : String(err));
		} finally {
			setRunning(false);
		}
	}

	return (
		<div className="qs-stack">
			{query.error ? <p className="qs-row-error">{query.error.message}</p> : null}
			<div className="qs-tool-picker">
				{tools.map(item => (
					<Button
						key={item.name}
						size="small"
						aria-pressed={item.name === tool?.name}
						type={item.name === tool?.name ? 'primary' : 'default'}
						onClick={() => {
							setToolName(item.name);
							setArgs(undefined);
						}}
					>
						{item.name}
					</Button>
				))}
			</div>
			<Field label="Arguments">
				<Input.TextArea
					className="mono-input"
					autoSize={{ minRows: 3, maxRows: 10 }}
					value={argsText}
					spellCheck={false}
					onChange={event => setArgs(event.target.value)}
				/>
			</Field>
			<div>
				<Button
					type="primary"
					icon={<Play size={16} />}
					loading={running}
					disabled={!tool}
					onClick={() => void run()}
				>
					Run
				</Button>
			</div>
			{error ? <p className="qs-row-error">{error}</p> : null}
			{result !== undefined ? (
				<div>
					<h4 className="qs-subhead">Result</h4>
					<JsonBlock value={result} />
				</div>
			) : null}
			<CodeBlock title="MCP client URL" code={url} />
			<CodeBlock
				title="Add it to an agent"
				code={`claude mcp add --transport http agentgateway ${url}`}
			/>
		</div>
	);
}
