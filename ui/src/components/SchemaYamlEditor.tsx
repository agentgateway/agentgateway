import { lazyEditor } from '@/components/LazyEditorBoundary';
import type { SchemaYamlMonacoProps } from '@/components/SchemaYamlMonaco';
import { parseYamlText } from '@/policies/policyUtils';

const SchemaYamlMonaco = lazyEditor(() =>
	import('@/components/SchemaYamlMonaco').then(module => module.SchemaYamlMonaco)
);

export type SchemaYamlEditorProps = SchemaYamlMonacoProps & {
	className?: string;
	invalid?: boolean;
};

export function SchemaYamlEditor({ className, invalid, ...editorProps }: SchemaYamlEditorProps) {
	return (
		<div className={editorClassName(className, invalid)}>
			<SchemaYamlMonaco {...editorProps} />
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
