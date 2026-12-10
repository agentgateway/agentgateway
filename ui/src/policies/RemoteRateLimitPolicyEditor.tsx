import { Button, Input } from 'antd';
import { Gauge, Plus, Trash2 } from 'lucide-react';
import { useMemo, useState } from 'react';

import {
	LostFieldsWarning,
	UnsupportedInForm,
	useMergedEdits,
	useRowKeys
} from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup } from '@/components/Primitives';
import type { DescriptorEntry, RemoteRateLimit } from '@/gateway-config';
import { tr, useAppLanguage } from '@/i18n';
import { hasUnsupportedTarget, TargetEditor, targetFrom } from '@/policies/PolicyFormControls';
import { PolicySection } from '@/policies/PolicyLayout';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import type { RemoteRateLimitDraft, TargetDraft } from '@/policies/types';
import type { SchemaHelp } from '@/schemaHelp';

type FailureMode = 'failClosed' | 'failOpen';
type DescriptorType = 'requests' | 'tokens';

type DescriptorDraft = {
	entries: Array<{ key: string; value: string }>;
	type: DescriptorType;
	cost: string;
	limitOverride: string;
};

export function RemoteRateLimitPolicyEditor(props: {
	formId?: string;
	remoteRateLimit: RemoteRateLimitDraft | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (remoteRateLimit: RemoteRateLimitDraft) => void;
}) {
	const unsupported =
		props.remoteRateLimit &&
		(isConditional(props.remoteRateLimit) || hasUnsupportedTarget(props.remoteRateLimit));
	const [domain, setDomain] = useState(
		props.remoteRateLimit && !isConditional(props.remoteRateLimit)
			? (props.remoteRateLimit.domain ?? '')
			: ''
	);
	const [target, setTarget] = useState<TargetDraft>(() =>
		targetFrom(props.remoteRateLimit, 'ratelimit.default.svc.cluster.local:8081')
	);
	const [failureMode, setFailureMode] = useState<FailureMode>(
		failureModeFrom(
			props.remoteRateLimit && !isConditional(props.remoteRateLimit)
				? props.remoteRateLimit.failureMode
				: undefined
		)
	);
	const [descriptors, setDescriptors] = useState<DescriptorDraft[]>(() =>
		descriptorDrafts(props.remoteRateLimit)
	);
	const language = useAppLanguage();
	const [attemptedSave, setAttemptedSave] = useState(false);
	const errors = useMemo(() => {
		void language;
		return validate(descriptors);
	}, [descriptors, language]);
	const rows = useRowKeys(descriptors.length);

	const merged = useMergedEdits(
		props.remoteRateLimit,
		unsupported ? props.remoteRateLimit : build()
	);

	if (unsupported) {
		return <UnsupportedInForm supports={tr('policies.remoteRateLimit.unsupportedShape')} />;
	}

	function build() {
		return cleanEmpty({
			...target,
			domain,
			descriptors: descriptors.map(descriptor =>
				cleanEmpty({
					entries: descriptor.entries,
					type: descriptor.type === 'requests' ? undefined : descriptor.type,
					cost: descriptor.cost.trim() || undefined,
					limitOverride: descriptor.limitOverride.trim() || undefined
				})
			),
			failureMode: failureMode === 'failClosed' ? undefined : failureMode
		}) as RemoteRateLimitDraft;
	}

	function save() {
		setAttemptedSave(true);
		if (errors.length) return;
		props.onSave(merged.value as RemoteRateLimitDraft);
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				save();
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			{attemptedSave && errors.length ? (
				<div className="field-error remote-rate-errors">{errors.join(' ')}</div>
			) : null}

			<PolicySection
				icon={<Gauge size={17} />}
				title={tr('policies.remoteRateLimit.serviceTitle')}
				description={tr('policies.remoteRateLimit.serviceDescription')}
			>
				<div className="form-grid">
					<Field
						label={tr('policies.remoteRateLimit.domain')}
						path="domain"
						tooltip={props.help.field<RemoteRateLimit>('RemoteRateLimit', 'domain')}
					>
						<Input
							value={domain}
							onChange={event => setDomain(event.target.value)}
							placeholder="agentgateway"
						/>
					</Field>
					<FieldGroup
						label={tr('policies.common.failureMode')}
						path="failureMode"
						tooltip={props.help.field<RemoteRateLimit>('RemoteRateLimit', 'failureMode')}
					>
						<EnumSelector<FailureMode>
							ariaLabel={tr('policies.common.failureMode')}
							value={failureMode}
							options={[
								{ value: 'failClosed', label: tr('policies.common.failClosed') },
								{ value: 'failOpen', label: tr('policies.common.failOpen') }
							]}
							schema={props.help.fieldNode<RemoteRateLimit>('RemoteRateLimit', 'failureMode')}
							onChange={setFailureMode}
						/>
					</FieldGroup>
				</div>
				<TargetEditor
					value={target}
					help={props.help}
					tooltip={props.help.field<RemoteRateLimit>('RemoteRateLimit', 'host')}
					onChange={setTarget}
				/>
			</PolicySection>

			<PolicySection
				icon={<Plus size={17} />}
				title={tr('policies.remoteRateLimit.descriptorsTitle')}
				description={tr('policies.remoteRateLimit.descriptorsDescription')}
			>
				<div className="remote-descriptor-list">
					{descriptors.map((descriptor, index) => (
						<DescriptorEditor
							key={rows.keys[index]}
							descriptor={descriptor}
							help={props.help}
							index={index}
							invalid={
								attemptedSave &&
								descriptor.entries.every(entry => !entry.key.trim() || !entry.value.trim())
							}
							onChange={next =>
								setDescriptors(
									descriptors.map((item, itemIndex) => (itemIndex === index ? next : item))
								)
							}
							onRemove={() => {
								rows.remove(index);
								setDescriptors(descriptors.filter((_, itemIndex) => itemIndex !== index));
							}}
						/>
					))}
				</div>
				<Button
					icon={<Plus size={16} />}
					onClick={() => setDescriptors([...descriptors, emptyDescriptor()])}
				>
					{tr('policies.remoteRateLimit.addDescriptor')}
				</Button>
			</PolicySection>
		</form>
	);
}

function DescriptorEditor(props: {
	descriptor: DescriptorDraft;
	help: SchemaHelp;
	index: number;
	invalid: boolean;
	onChange: (descriptor: DescriptorDraft) => void;
	onRemove: () => void;
}) {
	const rows = useRowKeys(props.descriptor.entries.length);

	function updateEntry(entryIndex: number, patch: Partial<{ key: string; value: string }>) {
		props.onChange({
			...props.descriptor,
			entries: props.descriptor.entries.map((entry, index) =>
				index === entryIndex ? { ...entry, ...patch } : entry
			)
		});
	}

	return (
		<div className={props.invalid ? 'remote-descriptor-card invalid' : 'remote-descriptor-card'}>
			<div className="remote-descriptor-header">
				<div>
					<strong>
						{tr('policies.remoteRateLimit.descriptorTitle', { index: props.index + 1 })}
					</strong>
					<small>
						{tr('policies.remoteRateLimit.entryCount', { count: props.descriptor.entries.length })}
					</small>
				</div>
				<Button
					danger
					aria-label={tr('policies.remoteRateLimit.removeDescriptorAriaLabel')}
					icon={<Trash2 size={16} />}
					onClick={props.onRemove}
				/>
			</div>
			<FieldGroup
				label={tr('policies.common.type')}
				path={`descriptors.${props.index}.type`}
				tooltip={props.help.field<DescriptorEntry>('DescriptorEntry', 'type')}
			>
				<EnumSelector<DescriptorType>
					ariaLabel={tr('policies.remoteRateLimit.descriptorTypeAriaLabel', {
						index: props.index + 1
					})}
					value={props.descriptor.type}
					schema={props.help.fieldNode<DescriptorEntry>('DescriptorEntry', 'type')}
					labels={{
						requests: tr('policies.rateLimit.typeRequests'),
						tokens: tr('policies.rateLimit.typeTokens')
					}}
					onChange={type => props.onChange({ ...props.descriptor, type })}
				/>
			</FieldGroup>
			<FieldGroup
				label={tr('policies.remoteRateLimit.entries')}
				path={`descriptors.${props.index}.entries`}
				tooltip={props.help.field<DescriptorEntry>('DescriptorEntry', 'entries')}
			>
				<div className="remote-entry-list">
					{props.descriptor.entries.map((entry, index) => (
						<div className="remote-entry-row" key={rows.keys[index]}>
							<Input
								className="mono-input compact"
								value={entry.key}
								onChange={event => updateEntry(index, { key: event.target.value })}
								placeholder={tr('policies.common.key')}
							/>
							<MiniMonacoEditor
								className="remote-entry-expression"
								language="cel"
								value={entry.value}
								onChange={value => updateEntry(index, { value })}
								placeholder='request.headers["x-user"]'
							/>
							<Button
								danger
								aria-label={tr('policies.remoteRateLimit.removeEntryAriaLabel')}
								icon={<Trash2 size={16} />}
								onClick={() => {
									rows.remove(index);
									const next = props.descriptor.entries.filter(
										(_, entryIndex) => entryIndex !== index
									);
									props.onChange({
										...props.descriptor,
										entries: next.length ? next : [{ key: '', value: '' }]
									});
								}}
							/>
						</div>
					))}
				</div>
				<Button
					icon={<Plus size={16} />}
					onClick={() =>
						props.onChange({
							...props.descriptor,
							entries: [...props.descriptor.entries, { key: '', value: '' }]
						})
					}
				>
					{tr('policies.remoteRateLimit.addEntry')}
				</Button>
			</FieldGroup>
			<div className="form-grid">
				<FieldGroup
					label={tr('policies.remoteRateLimit.costExpression')}
					path={`descriptors.${props.index}.cost`}
					tooltip={props.help.field<DescriptorEntry>('DescriptorEntry', 'cost')}
				>
					<MiniMonacoEditor
						className="mini-monaco-short"
						language="cel"
						value={props.descriptor.cost}
						onChange={cost => props.onChange({ ...props.descriptor, cost })}
						placeholder={props.descriptor.type === 'tokens' ? 'llm.totalTokens' : '1'}
					/>
				</FieldGroup>
				<FieldGroup
					label={tr('policies.remoteRateLimit.limitOverride')}
					path={`descriptors.${props.index}.limitOverride`}
					tooltip={props.help.field<DescriptorEntry>('DescriptorEntry', 'limitOverride')}
				>
					<MiniMonacoEditor
						className="mini-monaco-short"
						language="cel"
						value={props.descriptor.limitOverride}
						onChange={limitOverride => props.onChange({ ...props.descriptor, limitOverride })}
						placeholder='{"unit":"minute","requestsPerUnit":100}'
					/>
				</FieldGroup>
			</div>
		</div>
	);
}

function descriptorDrafts(value: RemoteRateLimitDraft | null | undefined): DescriptorDraft[] {
	if (!value || isConditional(value)) return [emptyDescriptor()];
	const descriptors = Array.isArray(value.descriptors) ? value.descriptors : [];
	return descriptors.length
		? descriptors.map(descriptor => ({
				entries: descriptor.entries?.length
					? descriptor.entries.map(entry => ({
							key: entry.key ?? '',
							value: entry.value ?? ''
						}))
					: [{ key: '', value: '' }],
				type: descriptor.type ?? 'requests',
				cost: descriptor.cost ?? '',
				limitOverride: descriptor.limitOverride ?? ''
			}))
		: [emptyDescriptor()];
}

function emptyDescriptor(): DescriptorDraft {
	return {
		entries: [{ key: 'user', value: 'request.headers["x-user"]' }],
		type: 'requests',
		cost: '',
		limitOverride: ''
	};
}

function failureModeFrom(value: RemoteRateLimitDraft['failureMode'] | undefined): FailureMode {
	return value === 'failOpen' || value === 'FailOpen' ? 'failOpen' : 'failClosed';
}

function isConditional(value: unknown) {
	return isRecord(value) && Array.isArray(value.conditional);
}

function validate(descriptors: DescriptorDraft[]) {
	const errors: string[] = [];
	if (
		!descriptors.length ||
		descriptors.every(descriptor =>
			descriptor.entries.every(entry => !entry.key.trim() || !entry.value.trim())
		)
	) {
		errors.push(tr('policies.remoteRateLimit.atLeastOneEntry'));
	}
	return errors;
}
