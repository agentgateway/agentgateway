import { useNavigate } from '@tanstack/react-router';
import { App, Button } from 'antd';
import { BookOpen, Cable, Check, ChevronRight, KeyRound, Pencil, Play, Trash2 } from 'lucide-react';
import { type ReactNode, useState } from 'react';

import { ButtonLink, ConfirmDialog } from '@/components/Primitives';
import { isQuickstartOnly } from '@/embed/embedMode';
import { docsUrl, flowPresets, flows, presets } from '@/quickstart/flows';
import { type FlowId, flowIds, type QuickstartState } from '@/quickstart/state';
import type { QuickstartGateway } from '@/quickstart/useQuickstartGateway';

/** What the flow created, where to go next, and a way to remove it all. */
export function Summary(props: {
	flow: FlowId;
	state: QuickstartState;
	gateway: QuickstartGateway;
	onBack: () => void;
	onOpenFlow: (flow: FlowId) => void;
}) {
	const { gateway, state, flow } = props;
	const { message } = App.useApp();
	const navigate = useNavigate();
	const [confirm, setConfirm] = useState(false);
	const [removing, setRemoving] = useState(false);
	const [error, setError] = useState<string>();
	const embed = isQuickstartOnly();
	const ids = flowPresets(flow, state).filter(
		id => gateway.live(id) || (id.endsWith('Cors') && gateway.status(id) !== 'missing')
	);
	const created = ids.filter(id => state.resources[id] && gateway.live(id));
	// The mock gateway stays while the other flow's route still uses it.
	const removable = created.filter(
		id =>
			id !== 'mockGateway' ||
			!(['mockRoute', 'toolsRoute'] as const).some(
				route => gateway.live(route) && !created.includes(route)
			)
	);

	const keepGoing: Array<{ key: string; icon: ReactNode; title: string; onClick: () => void }> = [
		...flowIds
			.filter(id => id !== flow)
			.map(id => {
				const Icon = flows[id].icon;
				return {
					key: id,
					icon: <Icon size={18} />,
					title: flows[id].title,
					onClick: () => props.onOpenFlow(id)
				};
			}),
		...(embed
			? []
			: [
					{
						key: 'client',
						icon: <Cable size={18} />,
						title: 'Connect a client',
						to: '/llm/client-setup'
					},
					{ key: 'key', icon: <KeyRound size={18} />, title: 'Create a key', to: '/llm/keys' },
					{ key: 'try', icon: <Play size={18} />, title: 'Try a model', to: '/llm/playground' }
				].map(item => ({ ...item, onClick: () => void navigate({ to: item.to }) })))
	];

	async function removeAll() {
		setRemoving(true);
		setError(undefined);
		try {
			const count = await gateway.removeCreated(removable);
			message.success(`Removed ${count} resources`);
			setConfirm(false);
		} catch (err) {
			setError(err instanceof Error ? err.message : String(err));
		} finally {
			setRemoving(false);
		}
	}

	return (
		<section className="qs-panel" aria-labelledby="qs-step-title">
			<div className="qs-panel-head">
				<div>
					<h3 id="qs-step-title">Here is what you created</h3>
					<p>{flows[flow].description}</p>
				</div>
			</div>
			<ul className="qs-summary-list">
				{ids.length === 0 ? <li className="qs-muted">Nothing was created in this flow.</li> : null}
				{ids.map(id => {
					const preset = presets[id];
					const Icon = preset.icon;
					const edited = gateway.status(id) === 'edited';
					return (
						<li key={id} className="qs-row">
							<span className="qs-row-icon">
								<Icon size={18} />
							</span>
							<div className="qs-row-text">
								<strong>{preset.title}</strong>
								<span>
									<code>{preset.name}</code>
								</span>
							</div>
							<span className="qs-pill ok">
								<Check size={14} />
								{state.resources[id] ? 'Created' : 'Already exists'}
								{edited ? (
									<span className="qs-edited">
										<Pencil size={11} /> Edited
									</span>
								) : null}
							</span>
							{embed ? null : (
								<ButtonLink to={preset.page} variant="text" aria-label={`Open ${preset.title}`}>
									Open
								</ButtonLink>
							)}
						</li>
					);
				})}
			</ul>
			<h4 className="qs-subhead">Keep going</h4>
			<div className="qs-flow-grid compact">
				{keepGoing.map(item => (
					<button type="button" key={item.key} className="qs-flow-card" onClick={item.onClick}>
						<span className="qs-flow-icon">{item.icon}</span>
						<span className="qs-flow-text">
							<strong>{item.title}</strong>
						</span>
						<ChevronRight className="qs-chevron" size={18} />
					</button>
				))}
			</div>
			<h4 className="qs-subhead">Read the docs</h4>
			<ul className="qs-docs">
				{flows[flow].docs.map(path => (
					<li key={path}>
						<a href={docsUrl(path)} target="_blank" rel="noreferrer">
							<BookOpen size={14} /> {docsUrl(path).replace('https://', '')}
						</a>
					</li>
				))}
			</ul>
			{error ? <p className="qs-row-error">{error}</p> : null}
			<footer className="qs-nav">
				<div className="qs-nav-left">
					<Button onClick={props.onBack}>Back</Button>
					<Button
						danger
						icon={<Trash2 size={16} />}
						disabled={gateway.readOnly || removable.length === 0}
						onClick={() => setConfirm(true)}
					>
						Remove quickstart resources
					</Button>
				</div>
				<Button
					type="primary"
					onClick={() => {
						message.success('🎉 Completed quickstart!');
						void navigate(embed ? { to: '/quickstart', search: {} } : { to: '/' });
					}}
				>
					Close Quickstart
				</Button>
			</footer>
			{confirm ? (
				<ConfirmDialog
					title="Remove these resources?"
					confirmLabel="Remove"
					destructive
					confirmDisabled={removing}
					onCancel={() => setConfirm(false)}
					onConfirm={() => void removeAll()}
				>
					<ul className="qs-remove-list">
						{removable.map(id => (
							<li key={id}>
								<code>{presets[id].name}</code>
								{gateway.status(id) === 'edited' ? ' (edited)' : ''}
							</li>
						))}
					</ul>
				</ConfirmDialog>
			) : null}
		</section>
	);
}
