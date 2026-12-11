import { Input } from 'antd';

import { FieldGroup, SegmentedControl } from '@/components/Primitives';
import type { FileOrInline } from '@/gateway-config';
import { isRecord } from '@/policies/policyUtils';

// A FileOrInline value: a literal string, or `{file: path}`. `default` leaves an optional
// secret unset.
export type SecretDraft = { mode: 'default' | 'inline' | 'file'; value: string };

export function secretFrom(value: unknown, unset: SecretDraft['mode'] = 'inline'): SecretDraft {
	if (isRecord(value) && typeof value.file === 'string') return { mode: 'file', value: value.file };
	if (typeof value === 'string') return { mode: 'inline', value };
	return { mode: unset, value: '' };
}

export function secretToValue(draft: SecretDraft): FileOrInline | undefined {
	if (draft.mode === 'default' || !draft.value.trim()) return undefined;
	return draft.mode === 'file' ? { file: draft.value.trim() } : draft.value;
}

export function SecretField(props: {
	label: string;
	tooltip?: string;
	hint?: string;
	path?: string;
	value: SecretDraft;
	onChange: (value: SecretDraft) => void;
	placeholder?: string;
	filePlaceholder?: string;
	// PEM keys and JSON credentials span lines; tokens and passwords do not.
	multiline?: boolean;
	missing?: boolean;
	// Label of the choice that leaves the secret unset.
	defaultLabel?: string;
}) {
	const set = (value: string) => props.onChange({ ...props.value, value });
	return (
		<FieldGroup
			label={props.label}
			tooltip={props.tooltip}
			hint={props.hint}
			path={props.path}
			missing={props.missing}
		>
			<div className="policy-editor-stack compact">
				<SegmentedControl<SecretDraft['mode']>
					ariaLabel={`${props.label} source`}
					value={props.value.mode}
					options={[
						...(props.defaultLabel
							? [{ value: 'default' as const, label: props.defaultLabel }]
							: []),
						{ value: 'inline', label: 'Inline' },
						{ value: 'file', label: 'File' }
					]}
					onChange={mode => props.onChange({ ...props.value, mode })}
				/>
				{props.value.mode === 'default' ? null : props.value.mode === 'file' ? (
					<Input
						aria-label={`${props.label} file`}
						value={props.value.value}
						onChange={event => set(event.target.value)}
						placeholder={props.filePlaceholder ?? '/etc/agentgateway/secret'}
					/>
				) : props.multiline ? (
					<Input.TextArea
						aria-label={props.label}
						className="mono-input"
						autoSize={{ minRows: 3, maxRows: 10 }}
						value={props.value.value}
						onChange={event => set(event.target.value)}
						placeholder={props.placeholder}
					/>
				) : (
					<Input.Password
						aria-label={props.label}
						value={props.value.value}
						onChange={event => set(event.target.value)}
						placeholder={props.placeholder}
					/>
				)}
			</div>
		</FieldGroup>
	);
}
