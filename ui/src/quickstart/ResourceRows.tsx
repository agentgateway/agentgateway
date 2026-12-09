import { Button, Input, Modal } from 'antd';
import { dump, load } from 'js-yaml';
import { Check, CircleAlert, Eye, Loader2, Pencil, Plus, RotateCcw } from 'lucide-react';
import { useState } from 'react';

import { ConfirmDialog, Tooltip, YamlBlock } from '@/components/Primitives';
import { type PresetId, presets, snapshotValue } from '@/quickstart/flows';
import type { QuickstartState } from '@/quickstart/state';
import { updateQuickstart } from '@/quickstart/store';
import type { QuickstartGateway, RowStatus } from '@/quickstart/useQuickstartGateway';

const readOnlyReason = 'The configuration is read-only.';

/** One card per preset: create it in one click, or edit it first. */
export function ResourceRows(props: {
	gateway: QuickstartGateway;
	state: QuickstartState;
	ids: PresetId[];
	providerKey?: string;
}) {
	const { gateway, ids } = props;
	const [pending, setPending] = useState<Set<PresetId>>(() => new Set());
	const [errors, setErrors] = useState<Partial<Record<PresetId, string>>>({});
	const [details, setDetails] = useState<PresetId>();
	const [editing, setEditing] = useState<PresetId>();
	const [resetting, setResetting] = useState<PresetId>();
	const statuses = Object.fromEntries(ids.map(id => [id, gateway.status(id)])) as Record<
		PresetId,
		RowStatus
	>;
	const missing = ids.filter(id => statuses[id] === 'missing');

	async function run(id: PresetId, draft?: unknown) {
		setPending(current => new Set(current).add(id));
		setErrors(current => ({ ...current, [id]: undefined }));
		try {
			await gateway.write(id, { draft, providerKey: props.providerKey });
			return true;
		} catch (err) {
			setErrors(current => ({
				...current,
				[id]: err instanceof Error ? err.message : String(err)
			}));
			return false;
		} finally {
			setPending(current => {
				const next = new Set(current);
				next.delete(id);
				return next;
			});
		}
	}

	async function createAll() {
		for (const id of missing) {
			if (!(await run(id))) return;
		}
	}

	return (
		<div className="qs-rows">
			{ids.map(id => {
				const preset = presets[id];
				const Icon = preset.icon;
				const status = statuses[id];
				return (
					<div className="qs-row" key={id}>
						<span className="qs-row-icon">
							<Icon size={18} />
						</span>
						<div className="qs-row-text">
							<strong>{preset.title}</strong>
							<span>{preset.summary}</span>
							{errors[id] ? <span className="qs-row-error">{errors[id]}</span> : null}
						</div>
						<div className="qs-row-actions">
							<Tooltip content="Details">
								<Button
									type="text"
									aria-label={`Details for ${preset.title}`}
									icon={<Eye size={16} />}
									onClick={() => setDetails(id)}
								/>
							</Tooltip>
							<Tooltip content="Edit">
								<Button
									type="text"
									aria-label={`Edit ${preset.title}`}
									icon={<Pencil size={16} />}
									disabled={gateway.readOnly || status === 'exists'}
									onClick={() => setEditing(id)}
								/>
							</Tooltip>
							{status === 'edited' ? (
								<Tooltip content="Reset to preset">
									<Button
										type="text"
										aria-label={`Reset ${preset.title} to preset`}
										icon={<RotateCcw size={16} />}
										onClick={() => setResetting(id)}
									/>
								</Tooltip>
							) : null}
						</div>
						<div className="qs-row-slot">
							<RowControl
								status={status}
								pending={pending.has(id)}
								failed={Boolean(errors[id])}
								title={preset.title}
								onCreate={() => void run(id)}
							/>
						</div>
					</div>
				);
			})}
			<div className="qs-create-all">
				{missing.length > 1 && ids.length > 1 ? (
					<Button
						icon={<Plus size={16} />}
						disabled={pending.size > 0}
						onClick={() => void createAll()}
					>
						Create all
					</Button>
				) : null}
			</div>
			{details ? (
				<Modal
					open
					centered
					transitionName=""
					maskTransitionName=""
					title={presets[details].title}
					footer={<Button onClick={() => setDetails(undefined)}>Close</Button>}
					onCancel={() => setDetails(undefined)}
				>
					<YamlBlock
						value={snapshotValue(details, gateway.live(details)?.value ?? gateway.value(details))}
					/>
				</Modal>
			) : null}
			{editing ? (
				<EditDialog
					key={editing}
					id={editing}
					gateway={gateway}
					state={props.state}
					onClose={() => setEditing(undefined)}
					onSave={async draft => {
						if (await run(editing, draft)) setEditing(undefined);
					}}
					saving={pending.has(editing)}
					error={errors[editing]}
				/>
			) : null}
			{resetting ? (
				<ConfirmDialog
					title={`Reset ${presets[resetting].title} to the preset?`}
					confirmLabel="Reset"
					onCancel={() => setResetting(undefined)}
					onConfirm={() => {
						const id = resetting;
						setResetting(undefined);
						void run(id);
					}}
				>
					Your changes to {presets[resetting].title} are replaced.
				</ConfirmDialog>
			) : null}
		</div>
	);
}

function RowControl(props: {
	status: RowStatus;
	pending: boolean;
	failed: boolean;
	title: string;
	onCreate: () => void;
}) {
	if (props.pending) {
		return (
			<Button type="primary" block disabled icon={<Loader2 size={16} className="spin" />}>
				Creating
			</Button>
		);
	}
	if (props.status === 'unavailable') {
		return (
			<Tooltip content={readOnlyReason}>
				<span className="qs-pill warn">
					<CircleAlert size={14} /> Not available
				</span>
			</Tooltip>
		);
	}
	if (props.status === 'missing') {
		return (
			<Button
				type="primary"
				block
				icon={props.failed ? <RotateCcw size={16} /> : <Plus size={16} />}
				aria-label={`${props.failed ? 'Retry' : 'Create'} ${props.title}`}
				onClick={props.onCreate}
			>
				{props.failed ? 'Retry' : 'Create'}
			</Button>
		);
	}
	return (
		<span className="qs-pill ok">
			<Check size={14} />
			{props.status === 'exists' ? 'Already exists' : 'Created'}
			{props.status === 'edited' ? (
				<span className="qs-edited">
					<Pencil size={11} /> Edited
				</span>
			) : null}
		</span>
	);
}

function EditDialog(props: {
	id: PresetId;
	gateway: QuickstartGateway;
	state: QuickstartState;
	saving: boolean;
	error?: string;
	onClose: () => void;
	onSave: (draft: unknown) => void;
}) {
	const initial =
		(props.state.drafts[props.id] as string | undefined) ??
		dump(
			snapshotValue(props.id, props.gateway.live(props.id)?.value ?? props.gateway.value(props.id)),
			{ noRefs: true, lineWidth: -1 }
		);
	const [text, setText] = useState(initial);
	const [parseError, setParseError] = useState<string>();

	function close() {
		// Closing keeps the draft for next time.
		updateQuickstart(current => ({ ...current, drafts: { ...current.drafts, [props.id]: text } }));
		props.onClose();
	}

	return (
		<Modal
			open
			centered
			width={640}
			transitionName=""
			maskTransitionName=""
			title={`Edit ${presets[props.id].title}`}
			onCancel={close}
			footer={
				<>
					<Button onClick={close}>Cancel</Button>
					<Button
						type="primary"
						loading={props.saving}
						onClick={() => {
							try {
								const draft = load(text);
								setParseError(undefined);
								updateQuickstart(current => {
									const drafts = { ...current.drafts };
									delete drafts[props.id];
									return { ...current, drafts };
								});
								props.onSave(draft);
							} catch (err) {
								setParseError(err instanceof Error ? err.message : String(err));
							}
						}}
					>
						Save
					</Button>
				</>
			}
		>
			<Input.TextArea
				className="qs-yaml-input mono-input"
				aria-label="Configuration YAML"
				value={text}
				autoSize={{ minRows: 8, maxRows: 22 }}
				spellCheck={false}
				onChange={event => setText(event.target.value)}
			/>
			{parseError || props.error ? (
				<p className="qs-row-error">{parseError ?? props.error}</p>
			) : null}
		</Modal>
	);
}
