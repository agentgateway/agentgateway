import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { FieldGroup, SegmentedControl } from '@/components/Primitives';
import type { ExtProc, ProcessingOptions } from '@/gateway-config';
import {
	FailureModeField,
	hasUnsupportedTarget,
	OptionCheckbox,
	TargetFields,
	targetFrom
} from '@/policies/PolicyFormControls';
import { PolicySteps } from '@/policies/PolicyLayout';
import { cleanEmpty, parseYamlText, toYamlMappingText } from '@/policies/policyUtils';
import { buildTransformation, ExpressionFields } from '@/policies/TransformationFields';
import type { ExtProcDraft } from '@/policies/types';
import type { DeepPath, SchemaHelp } from '@/schemaHelp';

type BodyMode = 'none' | 'buffered' | 'bufferedPartial' | 'fullDuplexStreamed';
type SendMode = 'send' | 'skip';

const bodyModes: Array<{ value: BodyMode; label: string }> = [
	{ value: 'fullDuplexStreamed', label: 'Full duplex streamed' },
	{ value: 'buffered', label: 'Buffered' },
	{ value: 'bufferedPartial', label: 'Buffered partial' },
	{ value: 'none', label: 'None' }
];

const sendModes: Array<{ value: SendMode; label: string }> = [
	{ value: 'send', label: 'Send' },
	{ value: 'skip', label: 'Skip' }
];

export function ExtProcPolicyEditor(props: {
	formId?: string;
	extProc: ExtProcDraft | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (value: ExtProcDraft) => void;
}) {
	const [step, setStep] = useState<number | null>(0);
	const [attempted, setAttempted] = useState(false);
	const errors: string[] = [];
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
	const [requestAttributes, setRequestAttributes] = useState(() =>
		Object.entries(props.extProc?.requestAttributes ?? {})
	);
	const [responseAttributes, setResponseAttributes] = useState(() =>
		Object.entries(props.extProc?.responseAttributes ?? {})
	);
	const [metadataText, setMetadataText] = useState(
		toYamlMappingText(props.extProc?.metadataContext)
	);
	const [metadataError, setMetadataError] = useState<string | null>(null);
	const requestFields = buildTransformation(requestAttributes, 'request attributes', errors);
	const responseFields = buildTransformation(responseAttributes, 'response attributes', errors);
	const preview = buildExtProc();
	const merged = useMergedEdits(props.extProc, preview);

	if (unsupportedTarget) {
		return <UnsupportedInForm supports="host targets" />;
	}

	function buildExtProc() {
		let metadataContext: unknown;
		try {
			metadataContext = metadataText.trim() ? parseYamlText(metadataText) : undefined;
		} catch {
			metadataContext = undefined;
		}
		return cleanEmpty(
			{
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
				requestAttributes: requestFields,
				responseAttributes: responseFields,
				metadataContext
			},
			['policies', 'metadataContext']
		) as ExtProcDraft;
	}

	function validateAttributes() {
		setAttempted(true);
		if (errors.length) {
			setStep(2);
			return false;
		}
		try {
			if (metadataText.trim()) parseYamlText(metadataText);
			setMetadataError(null);
			return true;
		} catch (err) {
			setStep(2);
			setMetadataError(err instanceof Error ? err.message : 'Invalid metadata YAML');
			return false;
		}
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				if (validateAttributes()) props.onSave(merged.value);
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
								tooltip={props.help.field<ExtProc>('ExtProc', 'host')}
								onChange={setTarget}
							>
								<FailureModeField
									value={failureMode}
									onChange={setFailureMode}
									tooltip={props.help.field<ExtProc>('ExtProc', 'failureMode')}
								/>
							</TargetFields>
						)
					},
					{
						title: 'Processing',
						content: (
							<>
								<div className="form-grid">
									<ModeSelect
										label="Request body"
										help={props.help}
										field="requestBodyMode"
										value={requestBodyMode}
										options={bodyModes}
										onChange={setRequestBodyMode}
									/>
									<ModeSelect
										label="Response body"
										help={props.help}
										field="responseBodyMode"
										value={responseBodyMode}
										options={bodyModes}
										onChange={setResponseBodyMode}
									/>
									<ModeSelect
										label="Request headers"
										help={props.help}
										field="requestHeaderMode"
										value={requestHeaderMode}
										segmented
										options={sendModes}
										onChange={setRequestHeaderMode}
									/>
									<ModeSelect
										label="Response headers"
										help={props.help}
										field="responseHeaderMode"
										value={responseHeaderMode}
										segmented
										options={sendModes}
										onChange={setResponseHeaderMode}
									/>
									<ModeSelect
										label="Request trailers"
										help={props.help}
										field="requestTrailerMode"
										value={requestTrailerMode}
										segmented
										options={sendModes}
										onChange={setRequestTrailerMode}
									/>
									<ModeSelect
										label="Response trailers"
										help={props.help}
										field="responseTrailerMode"
										value={responseTrailerMode}
										segmented
										options={sendModes}
										onChange={setResponseTrailerMode}
									/>
								</div>
								<OptionCheckbox
									checked={allowModeOverride}
									onChange={setAllowModeOverride}
									title="Allow mode override"
									description={props.help.field<ProcessingOptions>(
										'ProcessingOptions',
										'allowModeOverride'
									)}
								/>
							</>
						)
					},
					{
						title: 'Attributes and metadata',
						validate: validateAttributes,
						content: (
							<>
								{attempted && errors.length > 0 && <div className="field-error">{errors[0]}</div>}
								<FieldGroup
									label="Request attributes"
									tooltip={props.help.field<ExtProc>('ExtProc', 'requestAttributes')}
								>
									<ExpressionFields
										value={requestAttributes}
										noun="attribute"
										keyPlaceholder="Attribute name"
										onChange={setRequestAttributes}
									/>
								</FieldGroup>
								<FieldGroup
									label="Response attributes"
									tooltip={props.help.field<ExtProc>('ExtProc', 'responseAttributes')}
								>
									<ExpressionFields
										value={responseAttributes}
										noun="attribute"
										keyPlaceholder="Attribute name"
										onChange={setResponseAttributes}
									/>
								</FieldGroup>
								<FieldGroup
									label="Metadata context YAML"
									tooltip={props.help.field<ExtProc>('ExtProc', 'metadataContext')}
									className={metadataError ? 'invalid' : undefined}
									hint={metadataError ?? undefined}
								>
									<MiniMonacoEditor
										language="yaml"
										value={metadataText}
										onChange={value => {
											setMetadataText(value);
											setMetadataError(null);
										}}
										placeholder={'namespace:\n  key: CEL expression'}
									/>
								</FieldGroup>
							</>
						)
					}
				]}
			/>
		</form>
	);
}

function ModeSelect<T extends string>(props: {
	label: string;
	help: SchemaHelp;
	field: DeepPath<ProcessingOptions>;
	segmented?: boolean;
	value: T;
	options: Array<{ value: T; label: string }>;
	onChange: (value: T) => void;
}) {
	return (
		<FieldGroup
			label={props.label}
			tooltip={props.help.field<ProcessingOptions>('ProcessingOptions', props.field)}
		>
			{props.segmented ? (
				<SegmentedControl
					value={props.value}
					ariaLabel={props.label}
					options={props.options}
					onChange={props.onChange}
				/>
			) : (
				<EnumSelector
					ariaLabel={props.label}
					value={props.value}
					options={props.options}
					schema={props.help.fieldNode<ProcessingOptions>('ProcessingOptions', props.field)}
					onChange={props.onChange}
				/>
			)}
		</FieldGroup>
	);
}
