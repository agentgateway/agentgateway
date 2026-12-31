export async function sendChatCompletion(args: {
	baseUrl: string;
	model: string;
	apiKey?: string;
	useSession?: boolean;
	messages: Array<Record<string, unknown>>;
	tools?: unknown[];
	stream?: boolean;
	maxTokens?: number;
	disableReasoning?: boolean;
	signal?: AbortSignal;
	headers?: Record<string, string>;
}) {
	if (import.meta.env.MODE === 'demo') {
		const { demoChat } = await import('@/demo/api');
		return demoChat(args.model);
	}
	const url = `${args.baseUrl.replace(/\/$/, '')}/v1/chat/completions`;
	const headers: Record<string, string> = {
		...args.headers,
		'Content-Type': 'application/json'
	};
	if (args.apiKey) headers.Authorization = `Bearer ${args.apiKey}`;
	const response = await fetch(url, {
		method: 'POST',
		signal: args.signal,
		credentials: args.useSession ? 'same-origin' : 'omit',
		headers,
		body: JSON.stringify({
			model: args.model,
			messages: args.messages,
			max_tokens: args.maxTokens,
			reasoning_effort: args.disableReasoning ? 'none' : undefined,
			...(args.tools?.length ? { tools: args.tools, tool_choice: 'auto' } : {}),
			stream: Boolean(args.stream)
		})
	});
	const text = await response.text();
	const body = parseJsonOrText(text);
	if (!response.ok) {
		const error = body && typeof body === 'object' && 'error' in body && body.error;
		if (
			error &&
			typeof error === 'object' &&
			'message' in error &&
			typeof error.message === 'string'
		) {
			throw new Error(error.message);
		}
		throw new Error(text || `${response.status} ${response.statusText}`);
	}
	return body;
}

export async function testChatModel(args: {
	useSession: boolean;
	baseUrl: string;
	model: string;
	disableReasoning: boolean;
}) {
	const result = await sendChatCompletion({
		...args,
		messages: [{ role: 'user', content: 'Reply with only OK.' }],
		// Some providers count reasoning tokens against the completion limit.
		maxTokens: 64,
		signal: AbortSignal.timeout(30000)
	});
	if (
		!result ||
		typeof result !== 'object' ||
		!('choices' in result) ||
		!Array.isArray(result.choices) ||
		!result.choices[0]?.message
	) {
		throw new Error('The gateway did not return a chat completion.');
	}
}

function parseJsonOrText(text: string) {
	try {
		return JSON.parse(text) as unknown;
	} catch {
		return text;
	}
}

export type McpAuth = 'session' | 'none' | { bearerToken: string };

export async function sendMcpJsonRpc(args: {
	baseUrl: string;
	sessionId?: string;
	auth: McpAuth;
	body: unknown;
}) {
	if (import.meta.env.MODE === 'demo') {
		const { demoMcp } = await import('@/demo/api');
		return demoMcp(args.body);
	}
	const headers: Record<string, string> = {
		Accept: 'application/json, text/event-stream',
		'Content-Type': 'application/json'
	};
	if (args.sessionId) headers['mcp-session-id'] = args.sessionId;
	if (typeof args.auth === 'object' && args.auth.bearerToken.trim())
		headers.Authorization = `Bearer ${args.auth.bearerToken.trim()}`;
	let response: Response;
	try {
		response = await fetch(args.baseUrl, {
			method: 'POST',
			credentials: args.auth === 'session' ? 'same-origin' : 'omit',
			headers,
			body: JSON.stringify(args.body)
		});
	} catch (err) {
		throw new Error(playgroundFetchErrorMessage(args.baseUrl, err));
	}
	const text = await response.text();
	if (!response.ok) {
		throw new Error(
			text || `MCP gateway returned ${response.status} ${response.statusText} from ${args.baseUrl}`
		);
	}
	return {
		sessionId: response.headers.get('mcp-session-id'),
		body: parseMcpResponse(text, response.headers.get('content-type') ?? ''),
		status: response.status
	};
}

function playgroundFetchErrorMessage(url: string, err: unknown) {
	const browserMessage = err instanceof Error ? err.message : String(err);
	return `Could not reach ${url}: ${browserMessage}`;
}

function parseMcpResponse(text: string, contentType: string) {
	if (!text.trim()) return null;
	if (contentType.includes('text/event-stream')) {
		const events = text
			.split('\n\n')
			.map(event =>
				event
					.split('\n')
					.filter(line => line.startsWith('data:'))
					.map(line => line.slice(5).trim())
					.join('\n')
			)
			.filter(Boolean)
			.map(parseJsonOrText);
		return events.length === 1 ? events[0] : events;
	}
	return parseJsonOrText(text);
}
