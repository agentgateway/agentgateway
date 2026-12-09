import { Button, Input, Switch } from 'antd';
import { CheckCircle2, Send, XCircle } from 'lucide-react';
import { useState } from 'react';

import { ApiError } from '@/api/base';
import { sendChatCompletion } from '@/api/playgroundApi';
import { CodeBlock } from '@/quickstart/ResultPanels';
import { appendChat, type ChatMessage, type FlowId } from '@/quickstart/state';
import { updateQuickstart } from '@/quickstart/store';
import type { QuickstartGateway } from '@/quickstart/useQuickstartGateway';

export type ChatMode = 'chat' | 'guardrails' | 'keys' | 'rate-limit';

const chips: Record<ChatMode, string[]> = {
	chat: ['Hello!', 'What can a gateway do?', 'Write a haiku about proxies'],
	guardrails: ['My SSN is 123-45-6789', 'Email me at ada@test.dev'],
	keys: ['Hello!'],
	'rate-limit': ['Hello!']
};

type Result = { ok: boolean; status: number; text: string; tag?: string };

/** Sends one chat request through the gateway and labels what the gateway did with it. */
export function ChatPanel(props: {
	gateway: QuickstartGateway;
	flow: FlowId;
	mode: ChatMode;
	messages: ChatMessage[];
	onResult: (result: Result, withKey: boolean) => void;
}) {
	const { gateway } = props;
	const [prompt, setPrompt] = useState('');
	const [sending, setSending] = useState(false);
	const [withKey, setWithKey] = useState(true);
	const [burst, setBurst] = useState<number[]>([]);
	const [check, setCheck] = useState<{ withKey: boolean; withoutKey: boolean }>();
	const key = props.mode === 'keys' && !withKey ? undefined : gateway.chatKey;
	const port = gateway.llmEndpoint.baseUrl.match(/:(\d+)/)?.[1] ?? '4000';

	/** `apiKey` null sends no key; left out, it sends the panel's key. */
	async function send(content: string, apiKey: string | null | undefined = key): Promise<Result> {
		try {
			const body = (await sendChatCompletion({
				baseUrl: gateway.llmEndpoint.baseUrl,
				model: gateway.chatModel,
				apiKey: apiKey ?? undefined,
				messages: [{ role: 'user', content }]
			})) as { choices?: Array<{ message?: { content?: string } }> };
			const text = body?.choices?.[0]?.message?.content ?? JSON.stringify(body);
			return {
				ok: true,
				status: 200,
				text,
				tag: /<[A-Z_]+>/.test(text) ? 'Masked by guardrails' : undefined
			};
		} catch (err) {
			const status = err instanceof ApiError ? err.status : 0;
			const text =
				status === 0
					? `The gateway did not answer. Check that it is running on port ${port}.`
					: err instanceof Error
						? err.message
						: String(err);
			const tag =
				status === 401
					? 'Missing API key (401)'
					: status === 429
						? 'Rate limited (429)'
						: (status === 400 || status === 403) && gateway.live('guardrails')
							? 'Rejected by guardrails'
							: undefined;
			return { ok: false, status, text, tag };
		}
	}

	function record(content: string, result: Result) {
		const reply: ChatMessage = { role: 'assistant', content: result.text, tag: result.tag };
		updateQuickstart(current => ({
			...current,
			chats: {
				...current.chats,
				[props.flow]: appendChat(current.chats[props.flow], { role: 'user', content }, reply)
			}
		}));
	}

	async function submit(content: string) {
		if (!content.trim() || sending) return;
		setSending(true);
		const result = await send(content);
		record(content, result);
		props.onResult(result, Boolean(key));
		setPrompt('');
		setSending(false);
	}

	async function sendFive() {
		setSending(true);
		setBurst([]);
		for (let i = 0; i < 5; i++) {
			const result = await send('Hello!');
			setBurst(current => [...current, result.status]);
			props.onResult(result, Boolean(key));
		}
		setSending(false);
	}

	async function testKey() {
		setSending(true);
		const withResult = await send('Hello!', gateway.chatKey);
		const withoutResult = await send('Hello!', null);
		setCheck({ withKey: withResult.ok, withoutKey: !withoutResult.ok });
		props.onResult(withResult, true);
		setSending(false);
	}

	const curl = [
		`curl ${gateway.llmEndpoint.baseUrl.replace(/\/$/, '')}/v1/chat/completions \\`,
		"  -H 'Content-Type: application/json' \\",
		...(key ? [`  -H 'Authorization: Bearer ${key}' \\`] : []),
		`  -d '{"model": "${gateway.chatModel}", "messages": [{"role": "user", "content": "Hello!"}]}'`
	].join('\n');

	return (
		<div className="qs-chat">
			<div className="qs-chat-log" aria-live="polite">
				{props.messages.length === 0 ? (
					<p className="qs-placeholder">Pick a prompt below, or write your own.</p>
				) : (
					props.messages.map((message, index) => (
						// biome-ignore lint/suspicious/noArrayIndexKey: messages only grow and never reorder.
						<div key={index} className={`qs-message ${message.role}`}>
							{message.tag ? (
								<span className={`qs-tag ${message.tag.startsWith('Masked') ? 'info' : 'warn'}`}>
									{message.tag}
								</span>
							) : null}
							<p>{message.content}</p>
						</div>
					))
				)}
			</div>
			<div className="qs-chips">
				{chips[props.mode].map(chip => (
					<Button key={chip} size="small" disabled={sending} onClick={() => void submit(chip)}>
						{chip}
					</Button>
				))}
			</div>
			<form
				className="qs-chat-input"
				onSubmit={event => {
					event.preventDefault();
					void submit(prompt);
				}}
			>
				<Input
					aria-label="Message"
					placeholder="Send a message"
					value={prompt}
					onChange={event => setPrompt(event.target.value)}
				/>
				<Button
					type="primary"
					htmlType="submit"
					icon={<Send size={16} />}
					loading={sending}
					disabled={!prompt.trim()}
				>
					Send
				</Button>
			</form>
			{props.mode === 'keys' ? (
				<div className="qs-key-tools">
					<span className="qs-switch">
						<Switch
							id="qs-send-with-key"
							size="small"
							checked={withKey}
							onChange={setWithKey}
							disabled={!gateway.chatKey}
						/>
						<label htmlFor="qs-send-with-key">Send with key</label>
					</span>
					<Button disabled={sending || !gateway.chatKey} onClick={() => void testKey()}>
						Test the key
					</Button>
					{check ? (
						<ul className="qs-checks">
							<CheckLine ok={check.withKey}>With the key, the call works</CheckLine>
							<CheckLine ok={check.withoutKey}>
								Without a key, the gateway refuses the call
							</CheckLine>
						</ul>
					) : null}
				</div>
			) : null}
			{props.mode === 'rate-limit' ? (
				<div className="qs-key-tools">
					<Button disabled={sending} onClick={() => void sendFive()}>
						Send 5 requests
					</Button>
					<div className="qs-burst" role="status" aria-label="Request results">
						{burst.map((status, index) => (
							<span
								// biome-ignore lint/suspicious/noArrayIndexKey: one chip per request, in order.
								key={index}
								className={`qs-tag ${status === 200 ? 'ok' : 'warn'}`}
							>
								{status || 'Error'}
							</span>
						))}
					</div>
				</div>
			) : null}
			{props.mode === 'chat' ? <CodeBlock title="Copy as curl" code={curl} /> : null}
		</div>
	);
}

export function CheckLine(props: { ok: boolean; children: string }) {
	return (
		<li className={props.ok ? 'ok' : 'bad'}>
			{props.ok ? <CheckCircle2 size={16} /> : <XCircle size={16} />}
			{props.children}
		</li>
	);
}
