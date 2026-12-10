import { FileCode2, ShieldCheck } from 'lucide-react';
import { useState } from 'react';

import { useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector, type EnumSelectorOption } from '@/components/EnumSelector';
import { FieldGroup, StatusBanner } from '@/components/Primitives';
import { parseSchemaYamlEditorValue, SchemaYamlEditor } from '@/components/SchemaYamlEditor';
import type { BackendAuth } from '@/gateway-config';
import { tr } from '@/i18n';
import {
	emptyPassthroughDraft,
	type PassthroughDraft,
	PassthroughFields,
	passthroughDraftFromValue,
	passthroughDraftToValue
} from '@/policies/backendAuth/passthrough';
import { toYamlText } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

type AuthKind = 'passthrough' | 'raw';

function getAuthKindOptions(): Array<EnumSelectorOption<AuthKind>> {
	return [
		{
			value: 'passthrough',
			label: tr('policies.backendAuth.passthroughLabel'),
			description: tr('policies.backendAuth.passthroughDescription'),
			icon: <ShieldCheck size={16} />
		},
		{
			// "Raw YAML" is a permanent option, not just a fallback for shapes the
			// structured editors can't handle: it keeps schema-autocompleted YAML
			// authoring available for every method that doesn't have a structured
			// editor yet (key, gcp, aws, azure, copilot, oauth, crossAppAccess), and
			// stays as the escape hatch even once those land.
			value: 'raw',
			label: tr('policies.backendAuth.rawYamlLabel'),
			description: tr('policies.backendAuth.rawYamlDescription'),
			icon: <FileCode2 size={16} />
		}
	];
}

export function BackendAuthPolicyEditor(props: {
	formId?: string;
	backendAuth: BackendAuth | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (value: BackendAuth) => void;
}) {
	const [initial] = useState(() => draftFromBackendAuth(props.backendAuth));
	const [kind, setKind] = useState<AuthKind>(initial.kind);
	const [passthrough, setPassthrough] = useState<PassthroughDraft>(initial.passthrough);
	const [yamlText, setYamlText] = useState(() => initialYamlText(props.backendAuth));
	const [error, setError] = useState<string | null>(null);

	// Deliberately validates/autocompletes against the canonical BackendAuth
	// schema, not the BackendAuthCompat shim. The proxy still accepts the legacy
	// `key: <string|{file}>` shorthand, but the editor flags it so users are
	// steered toward the current `key.value` form — don't switch this to Compat.
	const schema = props.help.node(['$defs', 'BackendAuth']);
	const passthroughPreview = {
		passthrough: passthroughDraftToValue(passthrough)
	} as BackendAuth;
	const merged = useMergedEdits(
		props.backendAuth,
		kind === 'passthrough' ? passthroughPreview : parseOrUndefined(yamlText)
	);

	function save() {
		if (kind === 'passthrough') {
			props.onSave(merged.value as BackendAuth);
			return;
		}
		try {
			setError(null);
			const parsed = parseSchemaYamlEditorValue(yamlText);
			if (isEmptyValue(parsed)) {
				setError(tr('policies.backendAuth.cannotBeEmpty'));
				return;
			}
			props.onSave(parsed as BackendAuth);
		} catch (err) {
			setError(err instanceof Error ? err.message : tr('policies.common.invalidYaml'));
		}
	}

	const authKindOptions = getAuthKindOptions();

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				save();
			}}
		>
			<FieldGroup
				label={tr('policies.backendAuth.authMethod')}
				tooltip={props.help.definition('BackendAuth', tr('policies.backendAuth.authMethodTooltip'))}
			>
				<EnumSelector
					ariaLabel={tr('policies.backendAuth.authMethod')}
					value={kind}
					options={authKindOptions}
					onChange={next => {
						setKind(next);
						setError(null);
					}}
				/>
			</FieldGroup>

			{kind === 'passthrough' ? (
				<PassthroughFields value={passthrough} help={props.help} onChange={setPassthrough} />
			) : (
				<>
					{error ? (
						<StatusBanner state="bad" title={tr('policies.common.invalidYaml')}>
							{error}
						</StatusBanner>
					) : null}
					<FieldGroup label={tr('policies.backendAuth.yamlLabel')}>
						<SchemaYamlEditor
							path="agentgateway-policy-backend-auth-raw.yaml"
							schema={schema ?? {}}
							showLineNumbers={false}
							invalid={Boolean(error)}
							value={yamlText}
							onChange={value => {
								setYamlText(value);
								if (error) setError(null);
								// The YAML is the whole value, so it replaces the original.
								const parsed = parseOrUndefined(value);
								if (parsed !== undefined) merged.reset(parsed);
							}}
							onSave={save}
						/>
					</FieldGroup>
				</>
			)}
		</form>
	);
}

function isEmptyValue(value: unknown): boolean {
	return !value || (typeof value === 'object' && Object.keys(value).length === 0);
}

function initialYamlText(value: unknown) {
	return isEmptyValue(value) ? '' : toYamlText(value);
}

// -- Draft parsing --

type Draft = { kind: AuthKind; passthrough: PassthroughDraft };

// A brand-new policy (null/undefined) opens in the passthrough form. Anything
// already configured opens in the editor that can represent it: a recognized
// passthrough shape gets the structured form, everything else (key, gcp, aws,
// azure, the string-valued `copilot`, oauth, crossAppAccess) opens in the Raw
// YAML editor, which round-trips the value untouched, until its own structured
// editor lands in a follow-up PR.
function draftFromBackendAuth(value: BackendAuth | null | undefined): Draft {
	if (value && typeof value === 'object') {
		const v = value as Record<string, unknown>;
		if (v.passthrough !== undefined) {
			return {
				kind: 'passthrough',
				passthrough: passthroughDraftFromValue(v.passthrough as Record<string, unknown>)
			};
		}
		return { kind: 'raw', passthrough: emptyPassthroughDraft() };
	}
	return {
		kind: value === null || value === undefined ? 'passthrough' : 'raw',
		passthrough: emptyPassthroughDraft()
	};
}

function parseOrUndefined(text: string) {
	try {
		return parseSchemaYamlEditorValue(text);
	} catch {
		return undefined;
	}
}
