import { useQuery } from '@tanstack/react-query';
import { Link, useRouterState } from '@tanstack/react-router';
import { Button, Input, type InputRef } from 'antd';
import {
	BookOpen,
	ChevronRight,
	Circle,
	CircleCheck,
	CircleX,
	FileQuestionMark,
	Info,
	LayoutList,
	LifeBuoy,
	type LucideIcon,
	MessageCircleQuestionMark,
	MessageSquarePlus,
	RotateCcw,
	Send,
	TriangleAlert,
	X
} from 'lucide-react';
import {
	type FormEvent,
	type KeyboardEvent,
	useEffect,
	useLayoutEffect,
	useRef,
	useState,
	useSyncExternalStore
} from 'react';

import { searchLogs } from '@/api/logsApi';
import {
	type AreaKey,
	type AssistantContext,
	assistantExtension,
	type Block,
	type BlockState,
	buildRegistry,
	capMessages,
	chatForUser,
	emptyChat,
	feedbackUrl,
	intentVisible,
	matchIntent,
	parseChat,
	type Registry,
	type Reply,
	resolveDestination,
	resolveLinks,
	resolveReply,
	type StoredChat,
	type StoredMessage,
	serializeChat,
	storageKey,
	suggestions
} from '@/assistant';
import { assistantCatalogue } from '@/assistantIntents';
import { NextSteps, pageIcons } from '@/components/NextSteps';
import { Tooltip } from '@/components/Primitives';
import { corsNeedsUpdate } from '@/cors';
import { llmGatewayOrigin, mcpGatewayUrl } from '@/gatewayUrls';
import {
	runtimeConfigError,
	useConfigDumpMode,
	useConfigResourcesByKind,
	useRawGatewayConfig,
	useRuntimeInfo
} from '@/hooks';
import type { CorsPolicy } from '@/types';

// #region Store

// One chat shared by the launcher and the panel, kept in localStorage.
let chat: StoredChat = readStoredChat();
const listeners = new Set<() => void>();
let sequence = 0;

function readStoredChat() {
	try {
		return parseChat(localStorage.getItem(storageKey));
	} catch {
		return emptyChat;
	}
}

function setChat(update: (current: StoredChat) => StoredChat) {
	const next = update(chat);
	chat = { ...next, messages: capMessages(next.messages) };
	try {
		localStorage.setItem(storageKey, serializeChat(chat));
	} catch {
		// A full or blocked store: the chat still works, it just isn't kept.
	}
	for (const listener of listeners) listener();
}

function useChat() {
	return useSyncExternalStore(
		listener => {
			listeners.add(listener);
			return () => listeners.delete(listener);
		},
		() => chat
	);
}

function setOpen(open: boolean) {
	setChat(current => ({ ...current, open }));
	if (!open) document.getElementById('assistant-launcher')?.focus();
}

function messageId() {
	sequence += 1;
	return `${Date.now().toString(36)}-${sequence}`;
}

let registry: Registry | undefined;

// Built on first use, after any extension has registered.
function useRegistry() {
	registry ??= buildRegistry(assistantCatalogue, assistantExtension());
	return registry;
}

// #endregion

// #region Context

const areaIcons: Record<AreaKey, LucideIcon> = {
	start: pageIcons.Home,
	models: pageIcons.Bot,
	playground: pageIcons.Play,
	keys: pageIcons.KeyRound,
	client: pageIcons.Cable,
	guardrails: pageIcons.Shield,
	policies: pageIcons.Bolt,
	logs: pageIcons.ScrollText,
	mcp: pageIcons.Server,
	traffic: pageIcons.Network,
	settings: pageIcons.SlidersHorizontal,
	trouble: LifeBuoy,
	meta: MessageCircleQuestionMark
};

// Meta intents share an area, so each gets its own icon.
const intentIcons: Record<string, LucideIcon> = {
	topics: LayoutList,
	'page.about': FileQuestionMark,
	docs: BookOpen,
	about: Info,
	feedback: MessageSquarePlus
};

const stateIcons: Record<BlockState, LucideIcon> = {
	ok: CircleCheck,
	warn: TriangleAlert,
	bad: CircleX,
	info: Info
};

type CountQuery = {
	data?: { resources: unknown[] };
	forbidden: boolean;
	isLoading: boolean;
	error: Error | null;
};

const countOf = (query: CountQuery) =>
	query.forbidden || !query.data ? null : query.data.resources.length;

function addCounts(...values: Array<number | null>) {
	const known = values.filter((value): value is number => value != null);
	return known.length ? known.reduce((sum, value) => sum + value, 0) : null;
}

// fetch throws a TypeError when the gateway does not answer at all.
function plainError(error: Error | null | undefined) {
	if (!error) return null;
	return error instanceof TypeError
		? 'The gateway did not answer. Check it is running.'
		: error.message;
}

/** The facts replies read. Mounted only while the panel is open, so a closed panel costs nothing. */
function useAssistantContext(reg: Registry): AssistantContext {
	const path = useRouterState({ select: state => state.location.pathname });
	const runtime = useRuntimeInfo();
	const mode = useConfigDumpMode();
	const dump = mode.data?.mode === 'dump';
	const options = { enabled: mode.isSuccess && !dump };
	const model = useConfigResourcesByKind('llm.model', options);
	const virtualModel = useConfigResourcesByKind('llm.virtualModel', options);
	const provider = useConfigResourcesByKind('llm.provider', options);
	const apiKey = useConfigResourcesByKind('llm.apiKey', options);
	const llmPolicy = useConfigResourcesByKind('llm.policy', options);
	const mcpTarget = useConfigResourcesByKind('mcp.target', options);
	const mcpPolicy = useConfigResourcesByKind('mcp.policy', options);
	const gateway = useConfigResourcesByKind('traffic.gateway', options);
	const route = useConfigResourcesByKind('traffic.route', options);
	const tcpRoute = useConfigResourcesByKind('traffic.tcpRoute', options);
	const raw = useRawGatewayConfig(options);
	const logging = (raw.data?.config as { logging?: { database?: { url?: unknown } } } | undefined)
		?.logging;
	const logStore = Boolean(logging?.database?.url);
	const logs = useQuery({
		queryKey: ['assistantLogCount'],
		queryFn: () => searchLogs({ limit: 1 }),
		enabled: options.enabled && logStore,
		refetchInterval: 15_000,
		retry: false
	});
	const ext = reg.useFacts?.() ?? {};
	const queries = [
		model,
		virtualModel,
		provider,
		apiKey,
		llmPolicy,
		mcpTarget,
		mcpPolicy,
		gateway,
		route,
		tcpRoute,
		raw
	];
	const policies = llmPolicy.forbidden ? null : (llmPolicy.data?.resources ?? null);
	const policy = (id: string) => policies?.find(resource => resource.id === id)?.value;
	const apiKeyPolicy = policy('apiKey') as { mode?: AssistantContext['keyMode'] } | undefined;
	const guardrails = policy('guardrails') as
		| { request?: unknown[]; response?: unknown[] }
		| undefined;
	const sections = runtime.data?.config;
	const endpoints = sections?.endpoints;
	const user = runtime.data?.user;
	const llmSameOrigin = endpoints?.llm?.kind === 'sameOrigin';
	return {
		loading:
			runtime.isLoading ||
			mode.isLoading ||
			logs.isLoading ||
			queries.some(query => query.isLoading),
		error: plainError(
			runtime.error ??
				(dump ? null : runtimeConfigError(runtime.data)) ??
				queries.find(query => query.error && !('forbidden' in query && query.forbidden))?.error
		),
		path,
		dump,
		readOnly: runtime.data?.ui.configStoreMode === 'readOnly',
		reloadFailed: runtime.data?.configReload?.synchronized === false,
		llm: Boolean(sections?.llm),
		mcp: Boolean(sections?.mcp),
		traffic: Boolean(sections?.traffic),
		models: addCounts(countOf(model), countOf(virtualModel)),
		modelNames: (model.data?.resources ?? []).slice(0, 3).map(resource => resource.value.name),
		providers: countOf(provider),
		keys: countOf(apiKey),
		keyMode: policies ? (apiKeyPolicy ? (apiKeyPolicy.mode ?? 'optional') : null) : undefined,
		guardrails: Boolean(guardrails?.request?.length || guardrails?.response?.length),
		rateLimit: Boolean(policy('localRateLimit')),
		mcpServers: countOf(mcpTarget),
		mcpPolicies: mcpPolicy.forbidden
			? null
			: mcpPolicy.data
				? mcpPolicy.data.resources.filter(
						resource => resource.id !== 'cors' && !resource.id.endsWith(':cors')
					).length
				: null,
		gateways: countOf(gateway),
		routes: addCounts(countOf(route), countOf(tcpRoute)),
		logStore,
		logCount: logs.data ? logs.data.logs.length : null,
		llmCors:
			llmSameOrigin ||
			!policies ||
			!corsNeedsUpdate(policy('cors') as CorsPolicy | undefined, 'llm'),
		llmUrl: sections?.llm ? llmGatewayOrigin(endpoints?.llm) : null,
		mcpUrl: sections?.mcp ? mcpGatewayUrl(endpoints?.mcp) : null,
		user: user ? user.name || user.email || user.subject || null : null,
		ext
	};
}

// #endregion

// #region Launcher

const shortcut = /Mac|iPhone|iPad/.test(globalThis.navigator?.platform ?? '') ? '⌘/' : 'Ctrl+/';

/** Topbar button that opens the guide. Also owns the keyboard shortcut and the per-user reset. */
export function AssistantLauncher() {
	const { open } = useChat();
	const runtime = useRuntimeInfo();
	const user = runtime.data?.user;
	const userKey = user ? user.name || user.email || user.subject || null : null;
	const runtimeLoaded = runtime.isSuccess;

	useEffect(() => {
		if (runtimeLoaded && chat.user !== userKey) setChat(current => chatForUser(current, userKey));
	}, [runtimeLoaded, userKey]);

	useEffect(() => {
		function onKey(event: globalThis.KeyboardEvent) {
			if (event.key !== '/' || !(event.ctrlKey || event.metaKey)) return;
			// Monaco uses the same keys to toggle comments.
			if ((event.target as Element | null)?.closest?.('.monaco-editor')) return;
			event.preventDefault();
			setOpen(!chat.open);
		}
		window.addEventListener('keydown', onKey);
		return () => window.removeEventListener('keydown', onKey);
	}, []);

	return (
		<Tooltip content={`Guide (${shortcut})`}>
			<Button
				id="assistant-launcher"
				className="assistant-launcher"
				aria-label="Guide"
				aria-expanded={open}
				aria-controls="assistant-panel"
				onClick={() => setOpen(!open)}
				icon={<MessageCircleQuestionMark size={18} />}
			/>
		</Tooltip>
	);
}

// #endregion

// #region Panel

/** The non-modal guide panel. It renders nothing while closed. */
export function AssistantPanel() {
	const { open } = useChat();
	return open ? <PanelBody /> : null;
}

type Pending = { kind: 'intent'; id: string } | { kind: 'text'; text: string };

function PanelBody() {
	const reg = useRegistry();
	const ctx = useAssistantContext(reg);
	const { messages } = useChat();
	const [draft, setDraft] = useState('');
	const [pending, setPending] = useState<Pending | null>(null);
	const input = useRef<InputRef>(null);
	const log = useRef<HTMLDivElement>(null);
	const greeting = resolveReply('greeting', reg, ctx);
	const lastReply = [...messages].reverse().find(message => message.role === 'assistant');
	const last = lastReply?.role === 'assistant' ? lastReply : greeting;
	const suggested = ctx.loading || pending ? [] : suggestions(reg, ctx, last);

	useEffect(() => {
		input.current?.focus();
	}, []);

	// biome-ignore lint/correctness/useExhaustiveDependencies: scroll down when a message or the wait row arrives.
	useLayoutEffect(() => {
		if (log.current) log.current.scrollTop = log.current.scrollHeight;
	}, [messages.length, pending]);

	function answer(request: Pending) {
		let reply: Reply;
		if (request.kind === 'intent') {
			reply = resolveReply(request.id, reg, ctx);
		} else {
			const match = matchIntent(request.text, reg, ctx);
			reply =
				match.kind === 'match'
					? resolveReply(match.id, reg, ctx)
					: match.kind === 'choose'
						? resolveReply('choose', reg, ctx, { near: match.ids })
						: resolveReply('fallback', reg, ctx, { near: match.near });
		}
		const message: StoredMessage = { id: messageId(), role: 'assistant', ...reply, at: Date.now() };
		setChat(current => ({ ...current, messages: [...current.messages, message] }));
	}

	// Replies read counts, so a question asked while they load waits for them.
	useEffect(() => {
		if (pending && !ctx.loading) {
			setPending(null);
			answer(pending);
		}
	});

	function ask(text: string, request: Pending) {
		if (pending) return;
		const message: StoredMessage = { id: messageId(), role: 'user', text, at: Date.now() };
		setChat(current => ({ ...current, messages: [...current.messages, message] }));
		if (ctx.loading) setPending(request);
		else answer(request);
	}

	function askIntent(id: string) {
		const intent = reg.byId.get(id);
		if (intent) ask(intent.title, { kind: 'intent', id });
	}

	function submit(event: FormEvent) {
		event.preventDefault();
		const text = draft.trim();
		if (!text || pending) return;
		setDraft('');
		ask(text, { kind: 'text', text });
	}

	function startOver() {
		setPending(null);
		setChat(current => ({ ...current, messages: [] }));
		input.current?.focus();
	}

	function onKeyDown(event: KeyboardEvent) {
		if (event.key === 'Escape') {
			event.stopPropagation();
			setOpen(false);
		}
	}

	const view = { reg, ctx, onIntent: askIntent };
	return (
		<section
			id="assistant-panel"
			className="assistant-panel"
			role="dialog"
			aria-modal="false"
			aria-label="Guide"
			onKeyDown={onKeyDown}
		>
			<div className="assistant-log" role="log" aria-live="polite" ref={log}>
				{ctx.error ? (
					<StatusCard state="bad" title="The guide can't read your setup.">
						{ctx.error}
					</StatusCard>
				) : null}
				{messages.length === 0 ? (
					ctx.loading ? (
						<Skeleton />
					) : ctx.error ? null : (
						<AssistantMessage blocks={greeting.blocks} view={view} />
					)
				) : (
					messages.map(message =>
						message.role === 'user' ? (
							<p key={message.id} className="assistant-user">
								{message.text}
							</p>
						) : (
							<AssistantMessage key={message.id} blocks={message.blocks} view={view} />
						)
					)
				)}
				{pending ? <Skeleton /> : null}
			</div>
			<div className="assistant-suggestions">
				{suggested.map(id => (
					<IntentButton key={id} id={id} view={view} className="assistant-chip" />
				))}
			</div>
			<form className="assistant-input" onSubmit={submit}>
				<Input
					ref={input}
					value={draft}
					onChange={event => setDraft(event.target.value)}
					placeholder="Ask about models, keys, tools"
					aria-label="Message"
					autoComplete="off"
				/>
				<Tooltip content="Send">
					<Button
						type="primary"
						htmlType="submit"
						aria-label="Send"
						disabled={!draft.trim() || pending != null}
						icon={<Send size={16} />}
					/>
				</Tooltip>
			</form>
			<header className="assistant-header">
				<h2>
					<MessageCircleQuestionMark size={17} aria-hidden="true" />
					Guide
				</h2>
				<Button
					type="text"
					size="small"
					icon={<RotateCcw size={14} />}
					onClick={startOver}
					className="assistant-header-button"
				>
					Start over
				</Button>
				<Tooltip content="Close">
					<Button
						type="text"
						size="small"
						aria-label="Close"
						icon={<X size={16} />}
						onClick={() => setOpen(false)}
						className="assistant-header-button"
					/>
				</Tooltip>
			</header>
		</section>
	);
}

// #endregion

// #region Blocks

function Skeleton() {
	return (
		<div className="assistant-skeleton" role="status">
			<span className="sr-only">Checking your setup</span>
		</div>
	);
}

type View = { reg: Registry; ctx: AssistantContext; onIntent: (id: string) => void };

function AssistantMessage(props: { blocks: Block[]; view: View }) {
	return (
		<div className="assistant-reply">
			{props.blocks.map((block, index) => (
				// Blocks are frozen once sent, so their order never changes.
				// biome-ignore lint/suspicious/noArrayIndexKey: see above.
				<BlockView key={index} block={block} view={props.view} />
			))}
		</div>
	);
}

function BlockView({ block, view }: { block: Block; view: View }) {
	switch (block.type) {
		case 'text':
			return (
				<p className="assistant-text">
					<InlineCode text={block.text} />
				</p>
			);
		case 'steps':
			return (
				<ol className="assistant-steps">
					{block.items.map(item => (
						<li key={item}>
							<InlineCode text={item} />
						</li>
					))}
				</ol>
			);
		case 'status':
			return (
				<StatusCard state={block.state} title={block.title}>
					{block.text ? <InlineCode text={block.text} /> : null}
				</StatusCard>
			);
		case 'links':
			return <LinksView block={block} view={view} />;
		case 'checklist':
			return <ChecklistView items={block.items} view={view} />;
		case 'stats':
			return <StatsView items={block.items} view={view} />;
		case 'diagram':
			return <DiagramView name={block.name} view={view} />;
		case 'choices':
			return (
				<div className="assistant-choices">
					{block.intents
						.filter(id => intentVisible(view.reg, view.reg.byId.get(id), view.ctx))
						.map(id => (
							<IntentButton key={id} id={id} view={view} className="assistant-choice" />
						))}
				</div>
			);
	}
}

function InlineCode({ text }: { text: string }) {
	const parts = text.split(/(`[^`]+`)/g);
	return (
		<>
			{parts.map((part, index) =>
				part.startsWith('`') && part.endsWith('`') && part.length > 1 ? (
					// biome-ignore lint/suspicious/noArrayIndexKey: the text never changes.
					<code key={index}>{part.slice(1, -1)}</code>
				) : (
					part
				)
			)}
		</>
	);
}

function StatusCard(props: { state: BlockState; title: string; children?: React.ReactNode }) {
	const Icon = stateIcons[props.state];
	return (
		<div className={`assistant-card ${props.state}`}>
			<Icon size={16} aria-hidden="true" />
			<div>
				<strong>{props.title}</strong>
				{props.children ? <p>{props.children}</p> : null}
			</div>
		</div>
	);
}

function LinksView({ block, view }: { block: Extract<Block, { type: 'links' }>; view: View }) {
	const { links, deniedAll } = resolveLinks(view.reg, block.to, view.ctx);
	const docsHref = block.docs ? view.reg.docsUrl(block.docs) : undefined;
	if (!links.length && !docsHref && !block.feedback && !deniedAll) return null;
	return (
		<>
			{deniedAll ? (
				<StatusCard state="info" title="Your role can't open this page.">
					Ask an admin for access.
				</StatusCard>
			) : null}
			{links.length || docsHref || block.feedback ? (
				<NextSteps
					label={null}
					steps={links}
					docsHref={docsHref}
					docsLabel={block.docsLabel}
					extra={
						block.feedback ? (
							<Button
								size="small"
								icon={<MessageSquarePlus size={14} />}
								href={feedbackUrl}
								target="_blank"
								rel="noreferrer"
							>
								Open an issue
							</Button>
						) : null
					}
				/>
			) : null}
		</>
	);
}

function ChecklistView({ items, view }: { items: string[]; view: View }) {
	const rows = items.flatMap(key => {
		const check = view.reg.checks[key];
		return check ? [{ key, check, done: !view.ctx.loading && check.done(view.ctx) }] : [];
	});
	if (!rows.length) return null;
	const doneCount = rows.filter(row => row.done).length;
	return (
		<div className="assistant-checklist">
			<ul>
				{rows.map(({ key, check, done }) => {
					const dest = done ? null : resolveDestination(view.reg, check.to, view.ctx);
					const PageIcon = pageIcons[dest?.icon ?? ''];
					const content = (
						<>
							{done ? (
								<CircleCheck size={16} className="assistant-check-done" aria-label="Done" />
							) : (
								<Circle size={16} className="assistant-check-open" aria-label="To do" />
							)}
							<span>{check.label}</span>
							{PageIcon ? (
								<PageIcon size={14} className="assistant-check-page" aria-hidden="true" />
							) : null}
						</>
					);
					return (
						<li key={key} className={done ? 'done' : undefined}>
							{dest ? (
								<Link
									to={dest.to}
									hash={dest.hash}
									search={dest.search}
									className="assistant-check-row"
								>
									{content}
								</Link>
							) : (
								<div className="assistant-check-row">{content}</div>
							)}
						</li>
					);
				})}
			</ul>
			<p className="assistant-checklist-footer">
				{view.ctx.loading ? '–' : `${doneCount} of ${rows.length} done`}
			</p>
		</div>
	);
}

function StatsView({ items, view }: { items: string[]; view: View }) {
	const stats = items.flatMap(key => {
		const stat = view.reg.stats[key];
		return stat && (!stat.when || stat.when(view.ctx)) ? [{ key, stat }] : [];
	});
	if (!stats.length) return null;
	return (
		<div className="assistant-stats">
			{stats.map(({ key, stat }) => {
				const dest = resolveDestination(view.reg, stat.to, view.ctx);
				const Icon = pageIcons[stat.icon] ?? Info;
				const value = view.ctx.loading ? null : stat.value(view.ctx);
				const content = (
					<>
						<Icon size={15} aria-hidden="true" />
						<strong>{value ?? '–'}</strong>
						<span>{stat.label}</span>
					</>
				);
				return dest ? (
					<Link
						key={key}
						to={dest.to}
						hash={dest.hash}
						search={dest.search}
						className="assistant-stat"
					>
						{content}
					</Link>
				) : (
					<div key={key} className="assistant-stat">
						{content}
					</div>
				);
			})}
		</div>
	);
}

function DiagramView({ name, view }: { name: string; view: View }) {
	const diagram = view.reg.diagrams[name];
	if (!diagram) return null;
	return (
		<ol className="assistant-diagram" aria-label="Request path">
			{diagram.nodes.map((node, index) => {
				const Icon = pageIcons[node.icon] ?? Info;
				const on = !node.on || (!view.ctx.loading && node.on(view.ctx));
				return (
					<li key={node.label} className={on ? undefined : 'off'}>
						<span className="assistant-diagram-node">
							<Icon size={15} aria-hidden="true" />
							{node.label}
							{on ? null : <span className="sr-only"> (not set up)</span>}
						</span>
						{/* The arrow trails its node, so a wrapped line never starts with one. */}
						{index < diagram.nodes.length - 1 ? (
							<ChevronRight size={14} className="assistant-diagram-arrow" aria-hidden="true" />
						) : null}
					</li>
				);
			})}
		</ol>
	);
}

function IntentButton(props: { id: string; view: View; className: string }) {
	const intent = props.view.reg.byId.get(props.id);
	if (!intent) return null;
	const Icon = intentIcons[intent.id] ?? areaIcons[intent.area];
	return (
		<button
			type="button"
			className={props.className}
			onClick={() => props.view.onIntent(intent.id)}
		>
			<Icon size={14} aria-hidden="true" />
			<span>{intent.title}</span>
		</button>
	);
}

// #endregion
