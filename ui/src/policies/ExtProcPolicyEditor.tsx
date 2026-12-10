import { SlidersHorizontal } from 'lucide-react';
import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector, type EnumSelectorOption } from '@/components/EnumSelector';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { FieldGroup } from '@/components/Primitives';
import type { ExtProc, ProcessingOptions } from '@/gateway-config';
import { tr } from '@/i18n';
import {
	hasUnsupportedTarget,
	KeyValueEditor,
	OptionCheckbox,
	TargetEditor,
	targetFrom
} from '@/policies/PolicyFormControls';
import { PolicySection } from '@/policies/PolicyLayout';
import { cleanEmpty, parseYamlText, toYamlMappingText } from '@/policies/policyUtils';
import type { ExtProcDraft } from '@/policies/types';
import type { DeepPath, SchemaHelp } from '@/schemaHelp';

type BodyMode = 'none' | 'buffered' | 'bufferedPartial' | 'fullDuplexStreamed';
type SendMode = 'send' | 'skip';

function getBodyModes(): Array<EnumSelectorOption<BodyMode>> {
	return [
		{ value: 'fullDuplexStreamed', label: tr('policies.extProc.bodyModeFullDuplexStreamed') },
		{ value: 'buffered', label: tr('policies.extProc.bodyModeBuffered') },
		{ value: 'bufferedPartial', label: tr('policies.extProc.bodyModeBufferedPartial') },
		{ value: 'none', label: tr('common.none') }
	];
}

function getSendModes(): Array<EnumSelectorOption<SendMode>> {
	return [
		{ value: 'send', label: tr('policies.extProc.sendModeSend') },
		{ value: 'skip', label: tr('policies.extProc.sendModeSkip') }
	];
}

export function ExtProcPolicyEditor(props: {
	formId?: string;
	extProc: ExtProcDraft | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (value: ExtProcDraft) => void;
}) {
	const unsupportedTarget = hasUnsupportedTarget(props.extProc);
	const [target, setTarget] = useState(() => targetFrom(props.extProc));
	const [failureMode, setFailureMode] = useState<'failClosed' | 'failOpen'>(
		props.extProc?.failureMode ?? 'failClosed'
	);
	const options = props.extProc?.processingOptions ?? {};
	const [requestBodyMode, setRequestBodyMode] = useState<BodyMode>(
		options.requestBodyMode ?? 'fullDuplexStreamed'
	);
	const [responseBodyMode, setResponseBodyMode] = useState<BodyMode>(
		options.responseBodyMode ?? 'fullDuplexStreamed'
	);
	const [requestHeaderMode, setRequestHeaderMode] = useState<SendMode>(
		options.requestHeaderMode ?? 'send'
	);
	const [responseHeaderMode, setResponseHeaderMode] = useState<SendMode>(
		options.responseHeaderMode ?? 'send'
	);
	const [requestTrailerMode, setRequestTrailerMode] = useState<SendMode>(
		options.requestTrailerMode ?? 'send'
	);
	const [responseTrailerMode, setResponseTrailerMode] = useState<SendMode>(
		options.responseTrailerMode ?? 'send'
	);
	const [allowModeOverride, setAllowModeOverride] = useState(Boolean(options.allowModeOverride));
	const [requestAttributes, setRequestAttributes] = useState(
		props.extProc?.requestAttributes ?? {}
	);
	const [responseAttributes, setResponseAttributes] = useState(
		props.extProc?.responseAttributes ?? {}
	);
	const [metadataText, setMetadataText] = useState(
		toYamlMappingText(props.extProc?.metadataContext)
	);
	const [metadataError, setMetadataError] = useState<string | null>(null);
	const preview = buildExtProc();
	const merged = useMergedEdits(props.extProc, preview);

	if (unsupportedTarget) {
		return <UnsupportedInForm supports={tr('policies.common.unsupportedHostTargets')} />;
	}

	function buildExtProc() {
		let metadataContext: unknown;
		try {
			metadataContext = metadataText.trim() ? parseYamlText(metadataText) : undefined;
		} catch {
			metadataContext = undefined;
		}
		return cleanEmpty({
			...target,
			failureMode,
			processingOptions: {
				requestBodyMode,
				responseBodyMode,
				requestHeaderMode,
				responseHeaderMode,
				requestTrailerMode,
				responseTrailerMode,
				allowModeOverride: allowModeOverride ? true : undefined
			},
			requestAttributes: Object.keys(requestAttributes).length ? requestAttributes : undefined,
			responseAttributes: Object.keys(responseAttributes).length ? responseAttributes : undefined,
			metadataContext
		}) as ExtProcDraft;
	}

	function save() {
		try {
			if (metadataText.trim()) parseYamlText(metadataText);
			setMetadataError(null);
			props.onSave(merged.value);
		} catch (err) {
			setMetadataError(
				err instanceof Error ? err.message : tr('policies.extProc.invalidMetadataYaml')
			);
		}
	}

	const bodyModes = getBodyModes();
	const sendModes = getSendModes();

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
			<TargetEditor
				value={target}
				help={props.help}
				tooltip={props.help.field<ExtProc>('ExtProc', 'host')}
				onChange={setTarget}
			/>
			<PolicySection
				icon={<SlidersHorizontal size={17} />}
				title={tr('policies.extProc.behaviorTitle')}
				description={tr('policies.extProc.behaviorDescription')}
			>
				<FieldGroup
					label={tr('policies.common.failureMode')}
					tooltip={props.help.field<ExtProc>('ExtProc', 'failureMode')}
				>
					<EnumSelector
						ariaLabel={tr('policies.common.failureMode')}
						value={failureMode}
						options={[
							{ value: 'failClosed', label: tr('policies.common.failClosed') },
							{ value: 'failOpen', label: tr('policies.common.failOpen') }
						]}
						schema={props.help.fieldNode<ExtProc>('ExtProc', 'failureMode')}
						onChange={setFailureMode}
					/>
				</FieldGroup>
				<div className="form-grid">
					<ModeSelect
						label={tr('policies.extProc.requestBody')}
						help={props.help}
						field="requestBodyMode"
						value={requestBodyMode}
						options={bodyModes}
						onChange={setRequestBodyMode}
					/>
					<ModeSelect
						label={tr('policies.extProc.responseBody')}
						help={props.help}
						field="responseBodyMode"
						value={responseBodyMode}
						options={bodyModes}
						onChange={setResponseBodyMode}
					/>
					<ModeSelect
						label={tr('policies.extProc.requestHeaders')}
						help={props.help}
						field="requestHeaderMode"
						value={requestHeaderMode}
						options={sendModes}
						onChange={setRequestHeaderMode}
					/>
					<ModeSelect
						label={tr('policies.extProc.responseHeaders')}
						help={props.help}
						field="responseHeaderMode"
						value={responseHeaderMode}
						options={sendModes}
						onChange={setResponseHeaderMode}
					/>
					<ModeSelect
						label={tr('policies.extProc.requestTrailers')}
						help={props.help}
						field="requestTrailerMode"
						value={requestTrailerMode}
						options={sendModes}
						onChange={setRequestTrailerMode}
					/>
					<ModeSelect
						label={tr('policies.extProc.responseTrailers')}
						help={props.help}
						field="responseTrailerMode"
						value={responseTrailerMode}
						options={sendModes}
						onChange={setResponseTrailerMode}
					/>
				</div>
				<OptionCheckbox
					checked={allowModeOverride}
					onChange={setAllowModeOverride}
					title={tr('policies.extProc.allowModeOverride')}
					description={props.help.field<ProcessingOptions>(
						'ProcessingOptions',
						'allowModeOverride'
					)}
				/>
			</PolicySection>
			<PolicySection
				icon={<SlidersHorizontal size={17} />}
				title={tr('policies.extProc.attributesTitle')}
				description={tr('policies.extProc.attributesDescription')}
			>
				<KeyValueEditor
					label={tr('policies.extProc.requestAttributes')}
					tooltip={props.help.field<ExtProc>('ExtProc', 'requestAttributes')}
					values={requestAttributes}
					keyPlaceholder={tr('policies.common.key')}
					valuePlaceholder={tr('policies.common.celExpression')}
					valueKind="cel"
					onChange={setRequestAttributes}
				/>
				<KeyValueEditor
					label={tr('policies.extProc.responseAttributes')}
					tooltip={props.help.field<ExtProc>('ExtProc', 'responseAttributes')}
					values={responseAttributes}
					keyPlaceholder={tr('policies.common.key')}
					valuePlaceholder={tr('policies.common.celExpression')}
					valueKind="cel"
					onChange={setResponseAttributes}
				/>
				<FieldGroup
					label={tr('policies.extProc.metadataContextYaml')}
					tooltip={props.help.field<ExtProc>('ExtProc', 'metadataContext')}
					className={metadataError ? 'invalid' : undefined}
					hint={metadataError ?? undefined}
				>
					<MiniMonacoEditor
						language="yaml"
						value={metadataText}
						onChange={setMetadataText}
						placeholder={tr('policies.extProc.metadataContextPlaceholder')}
					/>
				</FieldGroup>
			</PolicySection>
		</form>
	);
}

function ModeSelect<T extends string>(props: {
	label: string;
	help: SchemaHelp;
	field: DeepPath<ProcessingOptions>;
	value: T;
	options: Array<EnumSelectorOption<T>>;
	onChange: (value: T) => void;
}) {
	return (
		<FieldGroup
			label={props.label}
			tooltip={props.help.field<ProcessingOptions>('ProcessingOptions', props.field)}
		>
			<EnumSelector
				ariaLabel={props.label}
				value={props.value}
				options={props.options}
				schema={props.help.fieldNode<ProcessingOptions>('ProcessingOptions', props.field)}
				onChange={props.onChange}
			/>
		</FieldGroup>
	);
}
