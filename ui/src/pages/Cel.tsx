import { Button } from 'antd';
import { dump, load } from 'js-yaml';
import { ExternalLink, Play } from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';

import { evaluateCel } from '@/api/celApi';
import { lazyEditor } from '@/components/LazyEditorBoundary';
import { FieldGroup, PageHeader, Panel, StatusBanner, YamlBlock } from '@/components/Primitives';
import sampleContext from '@/pages/celSampleContext.json';
import { pendingCelExpression } from '@/policies/AuthorizationPolicyEditor';

const CelExpressionEditor = lazyEditor(() =>
	import('@/pages/CelEditors').then(module => module.CelExpressionEditor)
);
const CelContextEditor = lazyEditor(() =>
	import('@/pages/CelEditors').then(module => module.CelContextEditor)
);

export function CelPage() {
	const [expression, setExpression] = useState(
		() => pendingCelExpression() ?? 'request.path.startsWith("/v1/") && metadata.tier == "prod"'
	);
	const [context, setContext] = useState(dump(sampleContext));
	const [result, setResult] = useState<unknown>(null);
	const [hasResult, setHasResult] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const [loading, setLoading] = useState(false);
	const runRef = useRef<() => void>(() => {});

	const run = useCallback(async () => {
		if (loading) return;
		setLoading(true);
		setError(null);
		try {
			const data = context.trim() ? load(context) : {};
			const response = await evaluateCel(expression, data);
			if (response.error) setError(response.error);
			setResult(response.result);
			setHasResult(true);
		} catch (err) {
			setError(err instanceof Error ? err.message : 'Evaluation failed');
		} finally {
			setLoading(false);
		}
	}, [context, expression, loading]);

	useEffect(() => {
		runRef.current = () => {
			void run();
		};
	}, [run]);

	const runFromEditor = useCallback(() => runRef.current(), []);

	return (
		<div className="page-stack">
			<PageHeader
				title="CEL Playground"
				description="Evaluate policy expressions against a sample or custom request."
				actions={
					<>
						<Button
							href="https://agentgateway.dev/docs/standalone/latest/reference/cel/"
							rel="noreferrer"
							target="_blank"
							icon={<ExternalLink size={16} />}
						>
							CEL reference
						</Button>
						<Button type="primary" loading={loading} icon={<Play size={16} />} onClick={run}>
							Evaluate
						</Button>
					</>
				}
			/>
			{error ? (
				<StatusBanner state="bad" title="CEL error">
					{error}
				</StatusBanner>
			) : null}
			<section className="two-column wide-left">
				<Panel>
					<FieldGroup label="Expression">
						<div className="editor-wrap short">
							<CelExpressionEditor
								value={expression}
								onChange={setExpression}
								onRun={runFromEditor}
							/>
						</div>
					</FieldGroup>
					<FieldGroup label="Request context YAML">
						<div className="editor-wrap">
							<CelContextEditor value={context} onChange={setContext} onRun={runFromEditor} />
						</div>
					</FieldGroup>
				</Panel>
				<Panel>
					<div className="section-heading">
						<h3>Result</h3>
						<p>YAML value returned by CEL evaluation.</p>
					</div>
					{hasResult ? <YamlBlock value={result ?? null} /> : null}
				</Panel>
			</section>
		</div>
	);
}
