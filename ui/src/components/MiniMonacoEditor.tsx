import { lazy, Suspense } from 'react';

import { EditorLoading } from '@/components/EditorLoading';

const MiniMonaco = lazy(() =>
	import('@/components/MiniMonaco').then(module => ({ default: module.MiniMonaco }))
);

export type MiniEditorProps = {
	className?: string;
	invalid?: boolean;
	language: 'cel' | 'json' | 'yaml';
	onChange: (value: string) => void;
	onSubmit?: () => void;
	placeholder?: string;
	value: string;
};

export function MiniMonacoEditor(props: MiniEditorProps) {
	return (
		<div className={miniEditorClassName(props.className, props.invalid)}>
			<Suspense fallback={<EditorLoading />}>
				<MiniMonaco {...props} />
			</Suspense>
		</div>
	);
}

function miniEditorClassName(className: string | undefined, invalid: boolean | undefined) {
	return ['editor-wrap', 'mini', 'mini-monaco-editor', className, invalid ? 'invalid' : null]
		.filter(Boolean)
		.join(' ');
}
