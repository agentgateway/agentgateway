import { Button, Checkbox, Input, type InputRef, Radio } from 'antd';
import { Plus } from 'lucide-react';
import { type ReactNode, useRef, useState } from 'react';

import { InputSuggestions } from '@/components/InputSuggestions';
import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import { TrafficPolicySection } from '@/pages/traffic/TrafficPolicySection';
import { isRecord } from '@/policies/policyUtils';
import type { TargetDraft } from '@/policies/types';

export type TargetMode = 'host' | 'service' | 'backend';

export function targetMode(value: unknown): TargetMode {
	if (value && typeof value === 'object' && !Array.isArray(value)) {
		if ('service' in value) return 'service';
		if ('backend' in value) return 'backend';
	}
	return 'host';
}

export function hasUnsupportedTarget(value: unknown) {
	return targetMode(value) !== 'host';
}

type TargetProps = {
	value: TargetDraft;
	tooltip?: string;
	onChange: (value: TargetDraft) => void;
};
export function TargetEditor(props: TargetProps) {
	return (
		<div className="policy-form-section">
			<div className="policy-form-section-header">
				<span className="policy-form-section-icon">
					<Plus size={17} />
				</span>
				<div>
					<h4>Target</h4>
					<p>External service the gateway calls for this policy.</p>
				</div>
			</div>
			<div className="policy-form-section-body">
				<TargetFields {...props} />
			</div>
		</div>
	);
}

export function TargetFields(props: TargetProps & { children?: ReactNode }) {
	return (
		<>
			<Field label="Host" tooltip={props.tooltip} path="host">
				<Input
					value={props.value.host}
					onChange={event => props.onChange({ ...props.value, host: event.target.value })}
					placeholder="host:port or unix:/path/to/socket"
				/>
			</Field>
			{props.children}
			<TrafficPolicySection
				title="Backend policies"
				schemaRoot="SimpleLocalBackendPolicies"
				policies={props.value.policies as Record<string, unknown> | null | undefined}
				onChange={policies => props.onChange({ ...props.value, policies: policies ?? undefined })}
			/>
		</>
	);
}

export function FailureModeField(props: {
	path?: string;
	value: 'failOpen' | 'failClosed';
	onChange: (value: 'failOpen' | 'failClosed') => void;
	tooltip?: string;
}) {
	return (
		<FieldGroup label="Failure mode" path={props.path ?? 'failureMode'} tooltip={props.tooltip}>
			<SegmentedControl
				ariaLabel="Failure mode"
				value={props.value}
				options={[
					{ value: 'failClosed', label: 'Fail closed' },
					{ value: 'failOpen', label: 'Fail open' }
				]}
				onChange={props.onChange}
			/>
		</FieldGroup>
	);
}

export function KeyValueEditor(props: {
	label?: string;
	tooltip?: string;
	values: Record<string, string>;
	keyPlaceholder?: string;
	valuePlaceholder?: string;
	valueKind?: 'text' | 'cel';
	quickKeys?: string[];
	onChange: (values: Record<string, string>) => void;
}) {
	const [keyDraft, setKeyDraft] = useState('');
	const [valueDraft, setValueDraft] = useState('');
	const valueRef = useRef<InputRef>(null);
	const entries = Object.entries(props.values);
	// Examples only while the list is empty, so they are not mistaken for an entry.
	const keyPlaceholder = entries.length ? 'name' : (props.keyPlaceholder ?? 'name');
	const valuePlaceholder =
		entries.length || !props.valuePlaceholder
			? props.valueKind === 'cel'
				? 'CEL expression'
				: 'value'
			: props.valuePlaceholder;

	function add() {
		const key = keyDraft.trim();
		if (!key) return;
		props.onChange({ ...props.values, [key]: valueDraft.trim() });
		setKeyDraft('');
		setValueDraft('');
	}

	const editor = (
		<div className="kv-editor">
			{entries.length ? (
				<div className="kv-list">
					{entries.map(([key, value]) => (
						<div className="kv-row" key={key}>
							<code>{key}</code>
							<span>{value}</span>
							<Button
								className="table-action danger"
								size="small"
								onClick={() => {
									const next = { ...props.values };
									delete next[key];
									props.onChange(next);
								}}
							>
								Remove
							</Button>
						</div>
					))}
				</div>
			) : (
				<div className="empty-inline">No values configured.</div>
			)}
			<InputSuggestions
				label={`${props.label ?? 'Key'} suggestions`}
				shape="round"
				suggestions={props.quickKeys?.filter(key => !(key in props.values)) ?? []}
				onPick={key => {
					setKeyDraft(key);
					window.requestAnimationFrame(() => valueRef.current?.focus());
				}}
			/>
			<div className="kv-add-row">
				<Input
					value={keyDraft}
					onChange={event => setKeyDraft(event.target.value)}
					placeholder={keyPlaceholder}
				/>
				<Input
					ref={valueRef}
					className={props.valueKind === 'cel' ? 'mono-input' : undefined}
					value={valueDraft}
					onChange={event => setValueDraft(event.target.value)}
					onKeyDown={event => {
						if (event.key === 'Enter') {
							event.preventDefault();
							add();
						}
					}}
					placeholder={valuePlaceholder}
				/>
				<Button onClick={add}>Add</Button>
			</div>
		</div>
	);
	return props.label ? (
		<FieldGroup label={props.label} tooltip={props.tooltip}>
			{editor}
		</FieldGroup>
	) : (
		editor
	);
}

export function targetFrom(value: unknown, fallbackHost = '127.0.0.1:9000'): TargetDraft {
	const target = isRecord(value) ? value : {};
	return {
		host: typeof target.host === 'string' ? target.host : fallbackHost,
		policies: target.policies
	};
}

// A bordered checkbox row with a bold title and an optional muted description.
export function OptionCheckbox(props: {
	checked: boolean;
	onChange: (checked: boolean) => void;
	title: string;
	description?: ReactNode;
}) {
	return (
		<Checkbox
			className="config-option-row"
			checked={props.checked}
			onChange={event => props.onChange(event.target.checked)}
		>
			<strong>{props.title}</strong>
			{props.description ? <small>{props.description}</small> : null}
		</Checkbox>
	);
}

// A radio group drawn as cards, each with a title and description.
export function OptionCards<T extends string>(props: {
	value: T;
	options: Array<{ value: T; label: string; description: string }>;
	onChange: (value: T) => void;
}) {
	return (
		<Radio.Group
			className="option-card-grid"
			value={props.value}
			onChange={event => props.onChange(event.target.value as T)}
		>
			{props.options.map(option => (
				<Radio className="option-card" value={option.value} key={option.value}>
					<strong>{option.label}</strong>
					<small>{option.description}</small>
				</Radio>
			))}
		</Radio.Group>
	);
}
