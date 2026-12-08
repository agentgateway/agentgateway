import { lazy, Suspense } from 'react';

import { EditorLoading } from '@/components/EditorLoading';
import { parseYamlText } from '@/policies/policyUtils';

const SchemaYamlMonaco = lazy(() =>
	import('@/components/SchemaYamlMonaco').then(module => ({ default: module.SchemaYamlMonaco }))
);

export type SchemaYamlEditorProps = {
	className?: string;
	invalid?: boolean;
	onChange: (value: string) => void;
	onSave?: () => void;
	path: string;
	schema: unknown;
	showLineNumbers?: boolean;
	value: string;
};

export function SchemaYamlEditor(props: SchemaYamlEditorProps) {
	return (
		<div className={editorClassName(props.className, props.invalid)}>
			<Suspense fallback={<EditorLoading />}>
				<SchemaYamlMonaco {...props} />
			</Suspense>
		</div>
	);
}

export function parseSchemaYamlEditorValue(value: string) {
	return value.trim() ? parseYamlText(value) : {};
}

function editorClassName(className: string | undefined, invalid: boolean | undefined) {
	return ['editor-wrap', 'schema-yaml-editor', className, invalid ? 'invalid' : null]
		.filter(Boolean)
		.join(' ');
}
