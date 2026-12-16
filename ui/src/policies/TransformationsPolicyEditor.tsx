import { ArrowDown, ArrowUp } from 'lucide-react';
import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { FieldGroup, StatusBanner } from '@/components/Primitives';
import type { HeaderModifier, LocalTransform } from '@/gateway-config';
import { CollapsiblePolicySection } from '@/policies/PolicyLayout';
import {
	buildHeaderModifier,
	buildTransformation,
	ExpressionFields,
	HeaderModifierEditor,
	headerRows
} from '@/policies/TransformationFields';
import type { TransformationDraft } from '@/policies/types';
import type { SchemaHelp } from '@/schemaHelp';

export function HeaderPolicyEditor(props: {
	formId?: string;
	direction: 'request' | 'response';
	headers?: HeaderModifier | null;
	onSave: (value: HeaderModifier | null) => void;
}) {
	const [rows, setRows] = useState(() => headerRows(props.headers));
	const [submitted, setSubmitted] = useState(false);
	const errors: string[] = [];
	const headers = buildHeaderModifier(rows, props.direction, errors, 'literal');
	const merged = useMergedEdits(props.headers, headers);
	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				setSubmitted(true);
				if (!errors.length) props.onSave(merged.value);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<HeaderModifierEditor value={rows} onChange={setRows} />
			{submitted && errors.length > 0 && (
				<StatusBanner state="bad" title="Invalid header">
					{errors[0]}
				</StatusBanner>
			)}
		</form>
	);
}

function transformForm(value?: LocalTransform | null) {
	return {
		headers: headerRows(value),
		body: value?.body ?? '',
		metadata: Object.entries(value?.metadata ?? {})
	};
}

export function TransformationsPolicyEditor(props: {
	formId?: string;
	transformations: TransformationDraft | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (value: TransformationDraft) => void;
}) {
	const [form, setForm] = useState(() => ({
		request: transformForm(props.transformations?.request),
		response: transformForm(props.transformations?.response)
	}));
	const [submitted, setSubmitted] = useState(false);
	const errors: string[] = [];
	const preview: TransformationDraft = {};
	const directions = ['request', 'response'] as const;
	for (const direction of directions) {
		const { headers, body, metadata } = form[direction];
		const fields = buildTransformation(metadata, `${direction} metadata`, errors);
		const transform: LocalTransform = { ...buildHeaderModifier(headers, direction, errors, 'cel') };
		if (body) transform.body = body;
		if (fields) transform.metadata = fields;
		const replace = props.transformations?.[direction]?.replace;
		if (replace) transform.replace = replace;
		if (Object.keys(transform).length) preview[direction] = transform;
	}
	const merged = useMergedEdits(props.transformations, preview);

	if (props.transformations && 'conditional' in props.transformations) {
		return <UnsupportedInForm supports="request and response transformations without conditions" />;
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				setSubmitted(true);
				if (!errors.length) props.onSave(merged.value);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			{directions.map(direction => {
				const value = form[direction];
				const count =
					value.headers.filter(row => row.name.trim()).length +
					value.metadata.filter(([name]) => name.trim()).length +
					Number(Boolean(value.body)) +
					Number(Boolean(preview[direction]?.replace));
				function update(patch: Partial<typeof value>) {
					setForm(current => ({ ...current, [direction]: { ...current[direction], ...patch } }));
				}
				return (
					<CollapsiblePolicySection
						key={direction}
						icon={direction === 'request' ? <ArrowUp size={17} /> : <ArrowDown size={17} />}
						title={direction === 'request' ? 'Request transformations' : 'Response transformations'}
						description={
							count
								? `${count} ${count === 1 ? 'operation' : 'operations'} configured`
								: 'No transformations configured'
						}
						defaultOpen={count > 0}
					>
						<FieldGroup label="Headers">
							<HeaderModifierEditor
								cel
								value={value.headers}
								onChange={headers => update({ headers })}
							/>
						</FieldGroup>
						<FieldGroup
							label="Body expression"
							tooltip={props.help.field<LocalTransform>('LocalTransform', 'body')}
						>
							<MiniMonacoEditor
								language="cel"
								value={value.body}
								onChange={body => update({ body })}
								placeholder="CEL expression"
							/>
						</FieldGroup>
						<FieldGroup
							label="Metadata"
							tooltip={props.help.field<LocalTransform>('LocalTransform', 'metadata')}
						>
							<ExpressionFields
								metadata
								value={value.metadata}
								onChange={metadata => update({ metadata })}
							/>
						</FieldGroup>
					</CollapsiblePolicySection>
				);
			})}
			{submitted && errors.length > 0 ? (
				<StatusBanner state="bad" title="Invalid transformation">
					{errors[0]}
				</StatusBanner>
			) : null}
		</form>
	);
}
