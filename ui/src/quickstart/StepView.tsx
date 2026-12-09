import { Button, Input } from 'antd';
import { BookOpen, ExternalLink, FlaskConical, KeyRound, Server, Wrench } from 'lucide-react';
import { type ReactNode, useCallback, useState } from 'react';

import { ButtonLink, Field, Tooltip } from '@/components/Primitives';
import { ProviderIcon } from '@/components/ProviderIcon';
import { isMockBackend, isQuickstartOnly } from '@/embed/embedMode';
import type { McpTool } from '@/mcp';
import { ChatPanel } from '@/quickstart/ChatPanel';
import { docsUrl, type PresetId, providerChoices, stepPresets, steps } from '@/quickstart/flows';
import { ResourceRows } from '@/quickstart/ResourceRows';
import { CallPanel, ClientPanel, LogsPanel, ToolsPanel } from '@/quickstart/ResultPanels';
import { Summary } from '@/quickstart/Summary';
import { type FlowId, flowSteps, type QuickstartState, type StepId } from '@/quickstart/state';
import { updateQuickstart } from '@/quickstart/store';
import type { QuickstartGateway } from '@/quickstart/useQuickstartGateway';

export function StepView(props: {
	flow: FlowId;
	step: StepId;
	state: QuickstartState;
	gateway: QuickstartGateway;
	onBack: () => void;
	onNext: () => void;
	onOpenFlow: (flow: FlowId) => void;
}) {
	const { flow, step, state, gateway } = props;
	const meta = steps[step];
	const ids = stepPresets(step, state);
	const [providerKey, setProviderKey] = useState('');
	const markDone = useCallback(
		(id: StepId) =>
			updateQuickstart(current =>
				current.done[id] ? current : { ...current, done: { ...current.done, [id]: true } }
			),
		[]
	);
	const onTools = useCallback(
		(tools: McpTool[]) => {
			if (tools.length) markDone('server');
		},
		[markDone]
	);
	const ok = (id: PresetId) => ['created', 'edited', 'exists'].includes(gateway.status(id));
	const modelOk = state.upstream.llm === 'provider' ? ok('providerModel') : ok('mockModel');
	const targetOk = ok(state.upstream.mcp === 'own' ? 'ownTarget' : 'demoTarget');
	const met: Record<StepId, boolean> = {
		model: modelOk && ok('llmCors'),
		chat: Boolean(state.done.chat),
		keys: ok('apiKeyPolicy') && ok('demoKey') && Boolean(state.done.keys),
		client: true,
		logs: true,
		guardrails: ok('guardrails') && Boolean(state.done.guardrails),
		'rate-limit': ok('rateLimit') && Boolean(state.done['rate-limit']),
		server: targetOk && ok('mcpCors') && Boolean(state.done.server),
		'tools-policy': ok('mcpAuthz'),
		call: Boolean(state.done.call),
		summary: true
	};
	const ready = gateway.readOnly || met[step];
	const list = flowSteps[flow];
	const isLastBeforeSummary = list[list.indexOf(step) + 1] === 'summary';
	const embed = isQuickstartOnly();

	if (step === 'summary') {
		return (
			<Summary
				flow={flow}
				state={state}
				gateway={gateway}
				onBack={props.onBack}
				onOpenFlow={props.onOpenFlow}
			/>
		);
	}

	const chatMode =
		step === 'chat' || step === 'guardrails' || step === 'keys' || step === 'rate-limit'
			? step
			: undefined;

	let results: ReactNode = null;
	if (chatMode) {
		results = (
			<ChatPanel
				gateway={gateway}
				flow={flow}
				mode={chatMode}
				messages={state.chats[flow] ?? []}
				onResult={(result, withKey) => {
					if (step === 'chat' && result.ok) markDone('chat');
					if (step === 'keys' && result.ok && withKey) markDone('keys');
					if (step === 'guardrails' && result.tag?.endsWith('guardrails')) markDone('guardrails');
					if (step === 'rate-limit' && result.status === 429) markDone('rate-limit');
				}}
			/>
		);
	} else if (step === 'client') {
		results = <ClientPanel gateway={gateway} />;
	} else if (step === 'logs') {
		results = <LogsPanel />;
	} else if (step === 'server' || step === 'tools-policy') {
		results = (
			<ToolsPanel
				gateway={gateway}
				state={state}
				enabled={targetOk && ok('mcpCors')}
				onTools={onTools}
			/>
		);
	} else if (step === 'call') {
		results = <CallPanel gateway={gateway} onCalled={() => markDone('call')} />;
	} else if (step === 'model') {
		results = (
			<p className="qs-placeholder">
				Create the rows on the left. The next step sends a request to {gateway.chatModel}.
			</p>
		);
	}

	return (
		<section className="qs-panel" aria-labelledby="qs-step-title">
			<div className="qs-panel-head">
				<div>
					<h3 id="qs-step-title">{meta.title}</h3>
					<p>{meta.help}</p>
				</div>
				<div className="qs-panel-links">
					{meta.docs ? (
						<Button
							type="text"
							icon={<BookOpen size={16} />}
							href={docsUrl(meta.docs)}
							target="_blank"
							rel="noreferrer"
						>
							Docs
						</Button>
					) : null}
					{meta.advanced && !embed ? (
						<ButtonLink to={meta.advanced.to} icon={<ExternalLink size={16} />}>
							Open {meta.advanced.label}
						</ButtonLink>
					) : null}
				</div>
			</div>
			<div className={ids.length ? 'qs-columns' : 'qs-columns single'}>
				{ids.length ? (
					<div className="qs-left">
						{step === 'model' ? (
							<UpstreamChoice state={state} providerKey={providerKey} onKey={setProviderKey} />
						) : null}
						{step === 'server' ? <McpChoice state={state} /> : null}
						<ResourceRows gateway={gateway} state={state} ids={ids} providerKey={providerKey} />
						{step === 'keys' && gateway.models.length > 1 ? (
							<p className="qs-inline-warn">Strict mode rejects every request without a key.</p>
						) : null}
					</div>
				) : null}
				<div className="qs-results">{results}</div>
			</div>
			<footer className="qs-nav">
				<Button onClick={props.onBack}>Back</Button>
				<div className="qs-nav-right">
					{!ready && meta.requirement ? <span className="qs-muted">{meta.requirement}</span> : null}
					<Tooltip content={ready ? undefined : meta.requirement}>
						<Button type="primary" disabled={!ready} onClick={props.onNext}>
							{isLastBeforeSummary ? 'Finish' : 'Next'}
						</Button>
					</Tooltip>
				</div>
			</footer>
		</section>
	);
}

function ChoiceCard(props: {
	selected: boolean;
	icon: ReactNode;
	title: string;
	description: string;
	onSelect: () => void;
}) {
	return (
		<button
			type="button"
			aria-pressed={props.selected}
			className={props.selected ? 'qs-choice selected' : 'qs-choice'}
			onClick={props.onSelect}
		>
			<span className="qs-choice-icon">{props.icon}</span>
			<span>
				<strong>{props.title}</strong>
				<span>{props.description}</span>
			</span>
		</button>
	);
}

function setUpstream(patch: Partial<QuickstartState['upstream']>) {
	updateQuickstart(current => ({ ...current, upstream: { ...current.upstream, ...patch } }));
}

function UpstreamChoice(props: {
	state: QuickstartState;
	providerKey: string;
	onKey: (key: string) => void;
}) {
	const { upstream } = props.state;
	// The in-browser demo has no provider to reach.
	if (isMockBackend()) return null;
	const choice =
		providerChoices.find(item => item.value === upstream.provider) ?? providerChoices[0];
	return (
		<div className="qs-choices-block">
			<h4 className="qs-subhead">Where should requests go?</h4>
			<div className="qs-choices">
				<ChoiceCard
					selected={upstream.llm === 'mock'}
					icon={<FlaskConical size={18} />}
					title="Built-in mock model"
					description="No API key needed. Replies echo your prompt."
					onSelect={() => setUpstream({ llm: 'mock' })}
				/>
				<ChoiceCard
					selected={upstream.llm === 'provider'}
					icon={<KeyRound size={18} />}
					title="Your provider"
					description="Use your own API key."
					onSelect={() => setUpstream({ llm: 'provider' })}
				/>
			</div>
			{upstream.llm === 'provider' ? (
				<div className="qs-provider-fields">
					<div className="qs-field">
						<span>Provider</span>
						<div className="qs-tool-picker">
							{providerChoices.map(item => (
								<Button
									key={item.value}
									aria-pressed={item.value === choice.value}
									type={item.value === choice.value ? 'primary' : 'default'}
									icon={<ProviderIcon provider={item.icon} />}
									onClick={() => setUpstream({ provider: item.value, model: item.model })}
								>
									{item.label}
								</Button>
							))}
						</div>
					</div>
					<Field label="Model">
						<Input
							value={upstream.model || choice.model}
							onChange={event => setUpstream({ model: event.target.value })}
						/>
					</Field>
					<Field label="API key" hint="Sent to the gateway only. This page does not store it.">
						<Input.Password
							value={props.providerKey}
							placeholder={choice.env}
							autoComplete="off"
							onChange={event => props.onKey(event.target.value)}
						/>
					</Field>
					<Button type="link" className="qs-link-button" onClick={() => props.onKey(choice.env)}>
						Use environment variable
					</Button>
				</div>
			) : null}
		</div>
	);
}

function McpChoice(props: { state: QuickstartState }) {
	const { upstream } = props.state;
	if (isMockBackend()) return null;
	return (
		<div className="qs-choices-block">
			<div className="qs-choices">
				<ChoiceCard
					selected={upstream.mcp === 'demo'}
					icon={<Wrench size={18} />}
					title="Built-in demo tools"
					description="Three tools served by the gateway. Nothing to install."
					onSelect={() => setUpstream({ mcp: 'demo' })}
				/>
				<ChoiceCard
					selected={upstream.mcp === 'own'}
					icon={<Server size={18} />}
					title="Your MCP server"
					description="Enter the URL of a running server."
					onSelect={() => setUpstream({ mcp: 'own' })}
				/>
			</div>
			{upstream.mcp === 'own' ? (
				<Field label="Server URL">
					<Input
						value={upstream.mcpUrl ?? 'http://localhost:3001/mcp'}
						onChange={event => setUpstream({ mcpUrl: event.target.value })}
					/>
				</Field>
			) : null}
		</div>
	);
}
