import { Button, Input, Tabs } from 'antd';
import { ChevronDown, ChevronRight, Plus } from 'lucide-react';
import { useState } from 'react';

import {
	LostFieldsWarning,
	UnsupportedInForm,
	useMergedEdits,
	useRowKeys
} from '@/components/EditorContracts';
import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import type { DescriptorEntry, RemoteRateLimit } from '@/gateway-config';
import {
	FailureModeField,
	hasUnsupportedTarget,
	TargetFields,
	targetFrom
} from '@/policies/PolicyFormControls';
import { PolicySteps } from '@/policies/PolicyLayout';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import {
	celInput,
	ExpressionFields,
	type TransformationRow
} from '@/policies/TransformationFields';
import type { RemoteRateLimitDraft, TargetDraft } from '@/policies/types';
import type { SchemaHelp } from '@/schemaHelp';

type FailureMode = 'failClosed' | 'failOpen';
type DescriptorType = 'requests' | 'tokens';

type DescriptorDraft = {
	entries: TransformationRow[];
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
	const [step, setStep] = useState<number | null>(0);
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
	const [attemptedSave, setAttemptedSave] = useState(false);
	const [active, setActive] = useState(0);
	const labels = descriptors.map(({ entries }) =>
		entries
			.map(([key]) => key.trim())
			.filter(Boolean)
			.join(' + ')
	);
	const rows = useRowKeys(descriptors.length);

	const merged = useMergedEdits(
		props.remoteRateLimit,
		unsupported ? props.remoteRateLimit : build()
	);

	if (unsupported) {
		return <UnsupportedInForm supports="a single remote rate limit with a host target" />;
	}

	function build() {
		return {
			...(cleanEmpty(
				{
					...target,
					domain,
					failureMode: failureMode === 'failClosed' ? undefined : failureMode
				},
				['policies']
			) as RemoteRateLimitDraft),
			descriptors: descriptors.map(descriptor => ({
				entries: descriptor.entries
					.filter(([key, value]) => key.trim() || value.trim())
					.map(([key, value]) => ({ key, value })),
				...(descriptor.type === 'tokens' ? { type: descriptor.type } : {}),
				...(descriptor.cost.trim() ? { cost: descriptor.cost.trim() } : {}),
				...(descriptor.limitOverride.trim()
					? { limitOverride: descriptor.limitOverride.trim() }
					: {})
			}))
		} as RemoteRateLimitDraft;
	}

	function validateDescriptors() {
		setAttemptedSave(true);
		const invalid = descriptors.findIndex(invalidEntries);
		if (invalid !== -1) {
			setActive(invalid);
			setStep(1);
			return false;
		}
		return true;
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				if (validateDescriptors()) props.onSave(merged.value as RemoteRateLimitDraft);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<PolicySteps
				active={step}
				onChange={setStep}
				steps={[
					{
						title: 'Target',
						summary: target.host,
						content: (
							<TargetFields
								value={target}
								tooltip={props.help.field<RemoteRateLimit>('RemoteRateLimit', 'host')}
								onChange={setTarget}
							>
								<Field
									label="Domain"
									path="domain"
									tooltip={props.help.field<RemoteRateLimit>('RemoteRateLimit', 'domain')}
								>
									<Input
										value={domain}
										onChange={event => setDomain(event.target.value)}
										placeholder="agentgateway"
									/>
								</Field>
								<FailureModeField
									value={failureMode}
									onChange={setFailureMode}
									tooltip={props.help.field<RemoteRateLimit>('RemoteRateLimit', 'failureMode')}
								/>
							</TargetFields>
						)
					},
					{
						title: 'Descriptors',
						validate: validateDescriptors,
						summary: labels.filter(Boolean).join(', ') || 'Add a key and CEL expression',
						content: (
							<>
								{descriptors.length > 1 && (
									<Tabs
										className="descriptor-tabs"
										activeKey={rows.keys[active]}
										onChange={key => setActive(rows.keys.indexOf(key))}
										items={labels.map((label, index) => ({
											key: rows.keys[index],
											label: `${index + 1}. ${label || 'New descriptor'}`
										}))}
									/>
								)}
								<DescriptorEditor
									key={rows.keys[active]}
									descriptor={descriptors[active]}
									help={props.help}
									index={active}
									invalid={attemptedSave && invalidEntries(descriptors[active])}
									onChange={next =>
										setDescriptors(
											descriptors.map((item, index) => (index === active ? next : item))
										)
									}
								/>
								<div className="descriptor-actions">
									<Button
										type="link"
										size="small"
										icon={<Plus size={14} />}
										onClick={() => {
											setAttemptedSave(false);
											setActive(descriptors.length);
											setDescriptors([...descriptors, emptyDescriptor()]);
										}}
									>
										Add descriptor
									</Button>
									{descriptors.length > 1 && (
										<Button
											danger
											type="link"
											size="small"
											onClick={() => {
												rows.remove(active);
												setActive(Math.min(active, descriptors.length - 2));
												setDescriptors(descriptors.filter((_, index) => index !== active));
											}}
										>
											Remove descriptor
										</Button>
									)}
								</div>
							</>
						)
					}
				]}
			/>
		</form>
	);
}

function DescriptorEditor(props: {
	descriptor: DescriptorDraft;
	help: SchemaHelp;
	index: number;
	invalid: boolean;
	onChange: (descriptor: DescriptorDraft) => void;
}) {
	const [overrides, setOverrides] = useState(
		Boolean(props.descriptor.cost || props.descriptor.limitOverride)
	);
	return (
		<>
			<FieldGroup
				label="Count"
				path={`descriptors.${props.index}.type`}
				tooltip={props.help.field<DescriptorEntry>('DescriptorEntry', 'type')}
			>
				<SegmentedControl<DescriptorType>
					ariaLabel="Count"
					value={props.descriptor.type}
					options={[
						{ value: 'requests', label: 'Requests' },
						{ value: 'tokens', label: 'Tokens' }
					]}
					onChange={type => props.onChange({ ...props.descriptor, type })}
				/>
			</FieldGroup>
			<FieldGroup
				label="Entries"
				className={props.invalid ? 'invalid' : undefined}
				hint={props.invalid ? 'Enter a key and a CEL expression for each entry.' : undefined}
				path={`descriptors.${props.index}.entries`}
				tooltip={props.help.field<DescriptorEntry>('DescriptorEntry', 'entries')}
			>
				<ExpressionFields
					value={props.descriptor.entries}
					noun="entry"
					keyPlaceholder="Key"
					onChange={entries => props.onChange({ ...props.descriptor, entries })}
				/>
			</FieldGroup>
			<div className="descriptor-options">
				<Button
					type="text"
					size="small"
					icon={overrides ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
					aria-expanded={overrides}
					onClick={() => setOverrides(!overrides)}
				>
					Cost and limit override
				</Button>
			</div>
			{overrides && (
				<div className="form-grid">
					<FieldGroup
						label="Cost expression"
						path={`descriptors.${props.index}.cost`}
						tooltip={props.help.field<DescriptorEntry>('DescriptorEntry', 'cost')}
					>
						<Input.TextArea
							{...celInput}
							aria-label="Cost expression"
							value={props.descriptor.cost}
							onChange={event => props.onChange({ ...props.descriptor, cost: event.target.value })}
							placeholder={props.descriptor.type === 'tokens' ? 'llm.totalTokens' : '1'}
						/>
					</FieldGroup>
					<FieldGroup
						label="Limit override"
						path={`descriptors.${props.index}.limitOverride`}
						tooltip={props.help.field<DescriptorEntry>('DescriptorEntry', 'limitOverride')}
					>
						<Input.TextArea
							{...celInput}
							aria-label="Limit override"
							value={props.descriptor.limitOverride}
							onChange={event =>
								props.onChange({ ...props.descriptor, limitOverride: event.target.value })
							}
							placeholder='{"unit":"minute","requestsPerUnit":100}'
						/>
					</FieldGroup>
				</div>
			)}
		</>
	);
}

function descriptorDrafts(value: RemoteRateLimitDraft | null | undefined): DescriptorDraft[] {
	if (!value || isConditional(value)) return [emptyDescriptor()];
	const descriptors = Array.isArray(value.descriptors) ? value.descriptors : [];
	return descriptors.length
		? descriptors.map(descriptor => ({
				entries: descriptor.entries?.length
					? descriptor.entries.map(
							(entry): TransformationRow => [entry.key ?? '', entry.value ?? '']
						)
					: [],
				type: descriptor.type ?? 'requests',
				cost: descriptor.cost ?? '',
				limitOverride: descriptor.limitOverride ?? ''
			}))
		: [emptyDescriptor()];
}

function emptyDescriptor(): DescriptorDraft {
	return {
		entries: [],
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

function invalidEntries(descriptor: DescriptorDraft) {
	const entries = descriptor.entries.filter(([key, value]) => key.trim() || value.trim());
	return !entries.length || entries.some(([key, value]) => !key.trim() || !value.trim());
}
