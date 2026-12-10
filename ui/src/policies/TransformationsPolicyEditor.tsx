import { Save } from 'lucide-react';
import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { FieldGroup } from '@/components/Primitives';
import type { LocalTransform } from '@/gateway-config';
import { tr } from '@/i18n';
import { ListEditor } from '@/policies/ListEditor';
import { KeyValueEditor } from '@/policies/PolicyFormControls';
import { CollapsiblePolicySection } from '@/policies/PolicyLayout';
import { cleanEmpty } from '@/policies/policyUtils';
import type { TransformationDraft, TransformDraft } from '@/policies/types';
import type { SchemaHelp } from '@/schemaHelp';

export function TransformationsPolicyEditor(props: {
	formId?: string;
	transformations: TransformationDraft | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (value: TransformationDraft) => void;
}) {
	const [request, setRequest] = useState<TransformDraft>(props.transformations?.request ?? {});
	const [response, setResponse] = useState<TransformDraft>(props.transformations?.response ?? {});
	const preview = cleanEmpty({ request, response }) as TransformationDraft;
	const merged = useMergedEdits(props.transformations, preview);

	if (props.transformations && 'conditional' in props.transformations) {
		return <UnsupportedInForm supports={tr('policies.transformations.unsupportedConditional')} />;
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				props.onSave(merged.value);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<TransformSection
				key={`request-${hasTransformContent(request)}`}
				title={tr('policies.transformations.requestTitle')}
				label="request"
				value={request}
				help={props.help}
				onChange={setRequest}
			/>
			<TransformSection
				key={`response-${hasTransformContent(response)}`}
				title={tr('policies.transformations.responseTitle')}
				label="response"
				value={response}
				help={props.help}
				onChange={setResponse}
			/>
		</form>
	);
}

function TransformSection(props: {
	title: string;
	label: 'request' | 'response';
	value: TransformDraft;
	help: SchemaHelp;
	onChange: (value: TransformDraft) => void;
}) {
	const summary = transformSummary(props.value, props.label);
	const isRequest = props.label === 'request';
	const headerPlaceholder = isRequest
		? tr('policies.transformations.requestHeaderPlaceholder')
		: tr('policies.transformations.responseHeaderPlaceholder');

	return (
		<CollapsiblePolicySection
			icon={<Save size={17} />}
			title={props.title}
			description={summary}
			defaultOpen={hasTransformContent(props.value)}
		>
			<KeyValueEditor
				label={
					isRequest
						? tr('policies.transformations.addRequestHeaders')
						: tr('policies.transformations.addResponseHeaders')
				}
				tooltip={props.help.field<LocalTransform>('LocalTransform', 'add')}
				values={props.value.add ?? {}}
				keyPlaceholder={headerPlaceholder}
				valuePlaceholder={tr('policies.common.celExpression')}
				valueKind="cel"
				onChange={add => props.onChange({ ...props.value, add })}
			/>
			<KeyValueEditor
				label={
					isRequest
						? tr('policies.transformations.setRequestHeaders')
						: tr('policies.transformations.setResponseHeaders')
				}
				tooltip={props.help.field<LocalTransform>('LocalTransform', 'set')}
				values={props.value.set ?? {}}
				keyPlaceholder={headerPlaceholder}
				valuePlaceholder={tr('policies.common.celExpression')}
				valueKind="cel"
				onChange={set => props.onChange({ ...props.value, set })}
			/>
			<ListEditor
				label={
					isRequest
						? tr('policies.transformations.removeRequestHeaders')
						: tr('policies.transformations.removeResponseHeaders')
				}
				tooltip={props.help.field<LocalTransform>('LocalTransform', 'remove')}
				values={props.value.remove ?? []}
				placeholder={headerPlaceholder}
				onChange={remove => props.onChange({ ...props.value, remove })}
			/>
			<FieldGroup
				label={
					isRequest
						? tr('policies.transformations.requestBodyExpression')
						: tr('policies.transformations.responseBodyExpression')
				}
				tooltip={props.help.field<LocalTransform>('LocalTransform', 'body')}
			>
				<MiniMonacoEditor
					language="cel"
					value={props.value.body ?? ''}
					onChange={body => props.onChange({ ...props.value, body })}
					placeholder={tr('policies.common.celExpression')}
				/>
			</FieldGroup>
			<KeyValueEditor
				label={tr('policies.common.metadata')}
				tooltip={props.help.field<LocalTransform>('LocalTransform', 'metadata')}
				values={props.value.metadata ?? {}}
				keyPlaceholder={tr('policies.common.metadataKey')}
				valuePlaceholder={tr('policies.common.celExpression')}
				valueKind="cel"
				onChange={metadata => props.onChange({ ...props.value, metadata })}
			/>
		</CollapsiblePolicySection>
	);
}

function hasTransformContent(value: TransformDraft) {
	return countTransformOperations(value) > 0;
}

function transformSummary(value: TransformDraft, label: 'request' | 'response') {
	const count = countTransformOperations(value);
	if (count === 0) {
		return label === 'request'
			? tr('policies.transformations.noRequestConfigured')
			: tr('policies.transformations.noResponseConfigured');
	}
	return tr('policies.transformations.operationCount', { count });
}

function countTransformOperations(value: TransformDraft) {
	return (
		Object.keys(value.add ?? {}).length +
		Object.keys(value.set ?? {}).length +
		(value.remove?.length ?? 0) +
		Object.keys(value.metadata ?? {}).length +
		(value.body ? 1 : 0)
	);
}
