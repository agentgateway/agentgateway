import { Braces, FileText, KeyRound } from 'lucide-react';

import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { FieldGroup } from '@/components/Primitives';
import { SourcedInput, SourceMenu, type SourceOption } from '@/components/SourcedInput';
import {
	type AuthorizationLocationDraft,
	authorizationLocationFrom,
	authorizationLocationToValue,
	CredentialLocationSetting
} from '@/policies/AuthorizationLocation';
import { secretFrom, secretToValue } from '@/policies/backendAuth/common';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

export type KeyDraft = {
	source: 'inline' | 'file' | 'expression';
	inline: string;
	file: string;
	expression: string;
	location: AuthorizationLocationDraft;
};

// Also reads the legacy shorthand, where `key` is the secret itself.
export function keyDraftFrom(value: unknown): KeyDraft {
	const key = isRecord(value) && !('file' in value) ? value : { value };
	const secret = secretFrom(key.value);
	return {
		source:
			typeof key.expression === 'string'
				? 'expression'
				: secret.mode === 'file'
					? 'file'
					: 'inline',
		inline: secret.mode === 'inline' ? secret.value : '',
		file: secret.mode === 'file' ? secret.value : '',
		expression: typeof key.expression === 'string' ? key.expression : '',
		location: authorizationLocationFrom(key.location)
	};
}

export function keyDraftToValue(draft: KeyDraft): unknown {
	return (
		cleanEmpty({
			value:
				draft.source === 'expression'
					? undefined
					: secretToValue({ mode: draft.source, value: draft[draft.source] }),
			expression: draft.source === 'expression' ? draft.expression.trim() : undefined,
			location: authorizationLocationToValue(draft.location)
		}) ?? {}
	);
}

const keySources: SourceOption<KeyDraft['source']>[] = [
	{
		value: 'inline',
		label: 'Value',
		description: 'Enter the key',
		icon: <KeyRound size={14} />,
		placeholder: 'sk-...',
		secret: true
	},
	{
		value: 'file',
		label: 'File',
		description: 'Read from a file',
		icon: <FileText size={14} />,
		placeholder: '/etc/agentgateway/api-key'
	},
	{
		value: 'expression',
		label: 'CEL',
		description: 'Compute with a CEL expression',
		icon: <Braces size={14} />
	}
];

export function KeyFields(props: {
	value: KeyDraft;
	help: SchemaHelp;
	onChange: (next: KeyDraft) => void;
}) {
	const patch = (next: Partial<KeyDraft>) => props.onChange({ ...props.value, ...next });
	const source = props.value.source;
	return (
		<>
			<FieldGroup
				label="Key"
				path={source === 'expression' ? 'key.expression' : 'key.value'}
				tooltip={props.help.field(
					'BackendAuth',
					source === 'expression' ? 'key.expression' : 'key.value'
				)}
				hint={
					source === 'file'
						? 'The file is watched, so rotating it takes effect without a restart.'
						: source === 'expression'
							? 'If it fails or does not return a string, the location is cleared instead.'
							: undefined
				}
				missing={!props.value[source].trim()}
			>
				{source === 'expression' ? (
					<div className="policy-editor-stack compact">
						<SourceMenu
							ariaLabel="Key source"
							value={source}
							options={keySources}
							onChange={next => patch({ source: next })}
						/>
						<MiniMonacoEditor
							className="micro"
							language="cel"
							value={props.value.expression}
							onChange={expression => patch({ expression })}
							placeholder={'request.headers["x-upstream-key"]'}
						/>
					</div>
				) : (
					<SourcedInput
						ariaLabel="Key"
						source={source}
						options={keySources}
						value={props.value[source]}
						onSourceChange={next => patch({ source: next })}
						onChange={value => patch({ [source]: value })}
					/>
				)}
			</FieldGroup>
			<CredentialLocationSetting
				value={props.value.location}
				help={props.help}
				defaultDescription="Default: Authorization: Bearer <key>"
				description="Override where the key is sent."
				allowExpression={false}
				onChange={location => patch({ location })}
			/>
		</>
	);
}
