import { lazyEditor } from '@/components/LazyEditorBoundary';
import type { MiniMonacoProps } from '@/components/MiniMonaco';

const MiniMonaco = lazyEditor(() =>
	import('@/components/MiniMonaco').then(module => module.MiniMonaco)
);

export type MiniEditorProps = MiniMonacoProps & {
	className?: string;
	invalid?: boolean;
};

export function MiniMonacoEditor({ className, invalid, ...editorProps }: MiniEditorProps) {
	return (
		<div className={miniEditorClassName(className, invalid)}>
			<MiniMonaco {...editorProps} />
		</div>
	);
}

function miniEditorClassName(className: string | undefined, invalid: boolean | undefined) {
	return ['editor-wrap', 'mini', 'mini-monaco-editor', className, invalid ? 'invalid' : null]
		.filter(Boolean)
		.join(' ');
}
