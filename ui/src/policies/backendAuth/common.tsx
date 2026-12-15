import { Input } from 'antd';
import { Cloud, FileText, KeyRound } from 'lucide-react';
import { useRef } from 'react';

import { EnumSelector } from '@/components/EnumSelector';
import { FieldGroup, SegmentedControl } from '@/components/Primitives';
import { SourcedInput, type SourceOption } from '@/components/SourcedInput';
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
	const drafts = useRef({ inline: '', file: '', default: '' });
	const setMode = (mode: SecretDraft['mode']) => {
		drafts.current[props.value.mode] = props.value.value;
		props.onChange({ mode, value: drafts.current[mode] });
	};
	const options: SourceOption<SecretDraft['mode']>[] = [
		...(props.defaultLabel
			? [
					{
						value: 'default' as const,
						label: 'Default',
						description: props.defaultLabel,
						icon: <Cloud size={14} />,
						placeholder: props.defaultLabel,
						empty: true
					}
				]
			: []),
		{
			value: 'inline',
			label: props.multiline ? 'Inline' : 'Value',
			description: 'Enter the value',
			icon: <KeyRound size={14} />,
			placeholder: props.placeholder,
			secret: !props.multiline
		},
		{
			value: 'file',
			label: 'File',
			description: 'Read from a file',
			icon: <FileText size={14} />,
			placeholder: props.filePlaceholder ?? '/etc/agentgateway/secret'
		}
	];
	return (
		<FieldGroup
			label={props.label}
			tooltip={props.tooltip}
			hint={props.multiline && props.value.mode !== 'inline' ? undefined : props.hint}
			path={props.path}
			missing={props.missing}
		>
			{props.multiline ? (
				<div className="multiline-secret">
					{props.defaultLabel ? (
						<EnumSelector<SecretDraft['mode']>
							ariaLabel={props.label}
							value={props.value.mode}
							options={options.map(({ value, label, icon }) => ({
								value,
								icon,
								label: value === 'default' ? props.defaultLabel : label
							}))}
							onChange={setMode}
						/>
					) : (
						<SegmentedControl<SecretDraft['mode']>
							ariaLabel={`${props.label} source`}
							value={props.value.mode}
							options={options.map(({ value, label }) => ({ value, label }))}
							onChange={setMode}
						/>
					)}
					{props.value.mode === 'file' ? (
						<Input
							aria-label={props.label}
							value={props.value.value}
							onChange={event => set(event.target.value)}
							placeholder={props.filePlaceholder ?? '/etc/agentgateway/secret'}
						/>
					) : props.value.mode === 'inline' ? (
						<Input.TextArea
							aria-label={props.label}
							className="mono-input"
							autoSize={{ minRows: 3, maxRows: 10 }}
							value={props.value.value}
							onChange={event => set(event.target.value)}
							placeholder={props.placeholder}
						/>
					) : null}
				</div>
			) : (
				<SourcedInput
					ariaLabel={props.label}
					source={props.value.mode}
					options={options}
					value={props.value.value}
					onSourceChange={setMode}
					onChange={set}
				/>
			)}
		</FieldGroup>
	);
}
