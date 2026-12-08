// Fills its editor-wrap while the lazily loaded Monaco chunk downloads.
export function EditorLoading() {
	return (
		<div className="editor-loading" aria-busy="true">
			Loading editor...
		</div>
	);
}
