import { Button, Input } from 'antd';
import {
	ChevronDown,
	ChevronRight,
	GripVertical,
	Plus,
	SlidersHorizontal,
	Trash2
} from 'lucide-react';
import { useRef, useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { FreeformCombobox } from '@/components/FreeformCombobox';
import { Field, FieldGroup, RevealFields, SegmentedControl } from '@/components/Primitives';
import type { Phase, Processor } from '@/gateway-config';
import { TrafficPolicySection } from '@/pages/traffic/TrafficPolicySection';
import { AuthPairs, authPairs } from '@/policies/backendAuth/AuthFields';
import { InlineRows } from '@/policies/InlineRows';
import { FailureModeField } from '@/policies/PolicyFormControls';
import { CollapsiblePolicySection } from '@/policies/PolicyLayout';
import { celInput, type TransformationRow } from '@/policies/TransformationFields';
import type { McpGuardrailsDraft } from '@/policies/types';
import type { SchemaHelp } from '@/schemaHelp';

type Method = [name: string, phase: Phase];
type ProcessorDraft = {
	id: number;
	kind: Processor['kind'];
	methods: Method[];
	host: string;
	failureMode: 'failOpen' | 'failClosed';
	metadata: TransformationRow[];
	policies?: Record<string, unknown> | null;
	condition: string;
	action: 'reject' | 'transform';
	reject: string;
	transform: string;
	original?: Processor;
};

const methodSuggestions = [
	'tools/call',
	'tools/list',
	'resources/read',
	'resources/list',
	'prompts/get',
	'prompts/list',
	'tools/*',
	'resources/*',
	'prompts/*',
	'*'
];
const phases: Array<{ value: Phase; label: string }> = [
	{ value: 'request', label: 'Request' },
	{ value: 'response', label: 'Response' },
	{ value: 'full', label: 'Both' },
	{ value: 'off', label: 'Off' }
];

function processorDraft(id: number, original?: Processor): ProcessorDraft {
	const remote = original?.kind === 'remote' ? original : undefined;
	const expression = original?.kind === 'expression' ? original : undefined;
	return {
		id,
		original,
		kind: original?.kind ?? 'remote',
		methods: original ? Object.entries(original.methods ?? {}) : [['tools/call', 'request']],
		host: typeof remote?.host === 'string' ? remote.host : '',
		failureMode: remote?.failureMode ?? 'failClosed',
		metadata: Object.entries(remote?.metadata ?? {}),
		policies: remote?.policies ? { ...remote.policies } : undefined,
		condition: expression?.condition ?? '',
		action: typeof expression?.transform === 'string' ? 'transform' : 'reject',
		reject: typeof expression?.reject === 'string' ? expression.reject : '',
		transform: typeof expression?.transform === 'string' ? expression.transform : ''
	};
}

function methodEntries(rows: Method[]) {
	return rows.map(([name, phase]): Method => [name.trim(), phase]).filter(([name]) => name);
}

function buildProcessor(draft: ProcessorDraft): Processor {
	const original = draft.original?.kind === draft.kind ? draft.original : undefined;
	const methods = Object.fromEntries(methodEntries(draft.methods));
	if (draft.kind === 'remote') {
		const metadata = authPairs(draft.metadata);
		const result: Processor = {
			...original,
			kind: 'remote',
			host: draft.host.trim(),
			failureMode: draft.failureMode,
			methods
		};
		if (metadata.length) result.metadata = Object.fromEntries(metadata);
		else delete result.metadata;
		if (draft.policies) result.policies = draft.policies;
		else delete result.policies;
		return result;
	}
	const { reject, transform, condition, ...other } = original ?? {};
	return {
		...other,
		kind: 'expression',
		methods,
		...(draft.condition.trim() ? { condition: draft.condition.trim() } : {}),
		...(draft.action === 'reject'
			? { reject: draft.reject }
			: { transform: draft.transform.trim() })
	};
}

function processorLabel(draft: ProcessorDraft) {
	if (draft.kind === 'remote') return draft.host.trim() || 'Remote service';
	return draft.action === 'reject' ? 'Reject with CEL' : 'Transform with CEL';
}

export function McpGuardrailsPolicyEditor(props: {
	formId?: string;
	guardrails: McpGuardrailsDraft | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (guardrails: McpGuardrailsDraft) => void;
}) {
	const initial = props.guardrails?.processors ?? [];
	const [items, setItems] = useState(() =>
		initial.length ? initial.map((item, index) => processorDraft(index, item)) : [processorDraft(0)]
	);
	const nextId = useRef(items.length);
	const [active, setActive] = useState<number | null>(initial.length > 1 ? null : 0);
	const [drag, setDrag] = useState<{ from: number; to: number } | null>(null);
	const [announcement, setAnnouncement] = useState('');
	function move(from: number, to: number) {
		if (from === to || to < 0 || to >= items.length) return;
		const next = [...items];
		const [moved] = next.splice(from, 1);
		next.splice(to, 0, moved);
		setItems(next);
		setAnnouncement(`${processorLabel(moved)} moved to position ${to + 1} of ${items.length}`);
	}
	const merged = useMergedEdits(props.guardrails, { processors: items.map(buildProcessor) });
	if (initial.some(item => item.kind === 'remote' && typeof item.host !== 'string')) {
		return (
			<UnsupportedInForm supports="expression processors and remote processors with a host target" />
		);
	}

	return (
		<form
			id={props.formId}
			className="mcp-processor-list"
			onDragOver={event => {
				if (!drag) return;
				event.preventDefault();
				event.dataTransfer.dropEffect = 'move';
				const headers = event.currentTarget.querySelectorAll<HTMLElement>(
					':scope > .mcp-processor-card > .guard-row'
				);
				let to = 0;
				headers.forEach((header, index) => {
					if (index === drag.from) return;
					const rect = header.getBoundingClientRect();
					// Dropping on another handle moves the processor into that slot in either direction.
					const threshold = index < drag.from ? rect.bottom : rect.top;
					if (event.clientY > threshold) to++;
				});
				if (to !== drag.to) setDrag({ ...drag, to });
			}}
			onDrop={event => {
				if (!drag) return;
				event.preventDefault();
				move(drag.from, drag.to);
				setDrag(null);
			}}
			onSubmit={event => {
				event.preventDefault();
				props.onSave(merged.value);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<span className="visually-hidden" role="status">
				{announcement}
			</span>
			{items.map((item, index) => {
				const open = items.length === 1 || active === item.id;
				const label = processorLabel(item);
				const methods = methodEntries(item.methods);
				const others = items.filter(other => other.id !== item.id);
				return (
					<section
						className={others.length ? 'mcp-processor-card' : undefined}
						key={item.id}
						data-dragging={drag?.from === index || undefined}
						data-drop={
							drag?.to === index && drag.from !== index
								? drag.from < index
									? 'after'
									: 'before'
								: undefined
						}
					>
						{others.length > 0 && (
							<div className="guard-row">
								<button
									type="button"
									className="processor-handle"
									draggable
									aria-label={`Reorder processor ${index + 1}, ${label}. Use up and down arrow keys.`}
									title="Drag to reorder or use the up and down arrow keys"
									onDragStart={event => {
										event.dataTransfer.effectAllowed = 'move';
										event.dataTransfer.setData('application/x-mcp-processor', String(item.id));
										const header = event.currentTarget.parentElement;
										if (header)
											event.dataTransfer.setDragImage(header, 16, header.offsetHeight / 2);
										setDrag({ from: index, to: index });
									}}
									onDragEnd={() => setDrag(null)}
									onKeyDown={event => {
										if (event.key !== 'ArrowUp' && event.key !== 'ArrowDown') return;
										event.preventDefault();
										const handle = event.currentTarget;
										move(index, index + (event.key === 'ArrowUp' ? -1 : 1));
										requestAnimationFrame(() => handle.focus());
									}}
								>
									<GripVertical size={18} />
								</button>
								<button
									type="button"
									className="guard-edit"
									aria-expanded={open}
									onClick={() => setActive(open ? null : item.id)}
								>
									<span>
										<strong>
											{index + 1}. {label}
										</strong>
										{!open && (
											<small>
												{methods
													.map(
														([name, phase]) =>
															`${name} · ${phases.find(option => option.value === phase)?.label}`
													)
													.join(', ')}
											</small>
										)}
									</span>
									{open ? <ChevronDown size={16} /> : <ChevronRight size={16} />}
								</button>
								<Button
									type="text"
									danger
									aria-label={`Remove processor ${index + 1}`}
									icon={<Trash2 size={15} />}
									onClick={() => {
										setItems(others);
										if (open) setActive(others[Math.min(index, others.length - 1)].id);
									}}
								/>
							</div>
						)}
						<div hidden={!open} className="mcp-processor-fields">
							<RevealFields onReveal={() => setActive(item.id)}>
								<ProcessorFields
									item={item}
									help={props.help}
									onChange={patch =>
										setItems(current =>
											current.map(row => (row.id === item.id ? { ...row, ...patch } : row))
										)
									}
								/>
							</RevealFields>{' '}
						</div>
					</section>
				);
			})}
			<Button
				type="link"
				size="small"
				icon={<Plus size={15} />}
				onClick={() => {
					const item = processorDraft(nextId.current++);
					setItems([...items, item]);
					setActive(item.id);
				}}
			>
				Add processor
			</Button>
		</form>
	);
}

function ProcessorFields(props: {
	item: ProcessorDraft;
	help: SchemaHelp;
	onChange: (patch: Partial<ProcessorDraft>) => void;
}) {
	const { item, help, onChange } = props;
	const tip = (field: string) => help.propertyDescription('Processor', [field]);
	const methods = methodEntries(item.methods);
	const duplicate = new Set(methods.map(([name]) => name)).size !== methods.length;
	return (
		<>
			<SegmentedControl<Processor['kind']>
				ariaLabel="Processor type"
				value={item.kind}
				options={[
					{ value: 'remote', label: 'Remote service' },
					{ value: 'expression', label: 'CEL expression' }
				]}
				onChange={kind => onChange({ kind })}
			/>
			<FieldGroup
				label="MCP methods"
				tooltip={tip('methods')}
				missing={!methods.length || duplicate}
				hint={duplicate ? 'Choose one phase per method.' : undefined}
			>
				<InlineRows<Method>
					value={item.methods}
					empty={['', 'request']}
					addLabel="Add method"
					deleteLabel="Remove method"
					rowClass={() => 'policy-field-row modify'}
					onChange={methods => onChange({ methods })}
				>
					{([name, phase], update) => (
						<>
							<FreeformCombobox
								ariaLabel="MCP method"
								value={name}
								placeholder="tools/call, prompts/*, or *"
								options={methodSuggestions.filter(
									option => option === name || !methods.some(([key]) => key === option)
								)}
								onChange={value => update([value, phase])}
							/>
							<EnumSelector<Phase>
								ariaLabel="Phase"
								value={phase}
								options={phases}
								onChange={value => update([name, value])}
							/>
						</>
					)}
				</InlineRows>
			</FieldGroup>
			{item.kind === 'remote' ? (
				<>
					<Field label="Host" tooltip={tip('host')} missing={!item.host.trim()}>
						<Input
							value={item.host}
							placeholder="guardrails.example.com:9000"
							onChange={event => onChange({ host: event.target.value })}
						/>
					</Field>
					<FailureModeField
						value={item.failureMode}
						tooltip={tip('failureMode')}
						onChange={failureMode => onChange({ failureMode })}
					/>
					<CollapsiblePolicySection
						className="advanced-settings"
						title="Advanced"
						icon={<SlidersHorizontal size={16} />}
						defaultOpen={!!(item.metadata.length || item.policies)}
						keepMounted
					>
						<AuthPairs
							label="Metadata"
							noun="entry"
							value={item.metadata}
							tooltip={tip('metadata')}
							onChange={metadata => onChange({ metadata })}
						/>
						<TrafficPolicySection
							title="Backend policies"
							schemaRoot="SimpleLocalBackendPolicies"
							policies={item.policies}
							onChange={policies => onChange({ policies })}
						/>
					</CollapsiblePolicySection>
				</>
			) : (
				<>
					<Field
						label="Condition"
						tooltip={tip('condition')}
						hint={
							item.condition.trim() ? undefined : 'Leave blank to apply to every matched method.'
						}
					>
						<Input.TextArea
							{...celInput}
							aria-label="Condition"
							placeholder={'mcp.tool.name == "delete_repo"'}
							value={item.condition}
							onChange={event => onChange({ condition: event.target.value })}
						/>
					</Field>
					<FieldGroup label="Action">
						<SegmentedControl<'reject' | 'transform'>
							ariaLabel="Action"
							value={item.action}
							options={[
								{ value: 'reject', label: 'Reject' },
								{ value: 'transform', label: 'Transform' }
							]}
							onChange={action => onChange({ action })}
						/>
					</FieldGroup>
					{item.action === 'reject' ? (
						<Field label="Reject message" tooltip={tip('reject')} missing={!item.reject.trim()}>
							<Input
								value={item.reject}
								placeholder="This tool is not allowed"
								onChange={event => onChange({ reject: event.target.value })}
							/>
						</Field>
					) : (
						<Field label="Transform" tooltip={tip('transform')} missing={!item.transform.trim()}>
							<Input.TextArea
								{...celInput}
								aria-label="Transform"
								value={item.transform}
								onChange={event => onChange({ transform: event.target.value })}
							/>
						</Field>
					)}
				</>
			)}
		</>
	);
}
