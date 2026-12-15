import { Button, Tag } from 'antd';
import { Braces, Pencil, Plus, Trash2 } from 'lucide-react';
import { useState } from 'react';

import { LostFieldsWarning, useMergedEdits, useRowKeys } from '@/components/EditorContracts';
import { EnumSelector, type EnumSelectorOption } from '@/components/EnumSelector';
import { lazyEditor } from '@/components/lazyEditor';
import { ButtonLink, EmptyState, StatusBanner } from '@/components/Primitives';
import type { AuthorizationDraft } from '@/policies/types';

const AuthorizationRuleMonaco = lazyEditor(() =>
	import('@/policies/AuthorizationRuleMonaco').then(module => module.AuthorizationRuleMonaco)
);

type RuleEffect = 'allow' | 'deny' | 'require';
export type AuthzRule = {
	effect: RuleEffect;
	expression: string;
};

const defaultNewRule = 'request.path.startsWith("/v1/")';
const celPlaygroundExpressionKey = 'agw.cel.pendingExpression';
const effectColor: Record<RuleEffect, string | undefined> = {
	allow: 'success',
	deny: 'error',
	require: undefined
};

const effectOptions: Array<EnumSelectorOption<RuleEffect>> = [
	{ value: 'allow', label: 'Allow', description: 'Permit matching requests.' },
	{ value: 'deny', label: 'Deny', description: 'Reject matching requests.' },
	{
		value: 'require',
		label: 'Require',
		description: 'Require this expression to be true.'
	}
];

export function AuthorizationPolicyEditor(props: {
	formId?: string;
	authorization: AuthorizationDraft | null | undefined;
	newRuleExpression?: string;
	onSave: (authorization: AuthorizationDraft) => void;
}) {
	const [rules, setRules] = useState<AuthzRule[]>(() => initialRules(props.authorization));
	const [submitted, setSubmitted] = useState(false);
	const errors = validateRules(rules);
	const merged = useMergedEdits(props.authorization, buildAuthorization(rules));

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				setSubmitted(true);
				if (!Object.keys(errors).length) props.onSave(merged.value);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<AuthorizationRules
				rules={rules}
				errors={submitted ? errors : {}}
				newRuleExpression={props.newRuleExpression ?? defaultNewRule}
				onChange={setRules}
			/>
			{submitted && Object.keys(errors).length ? (
				<StatusBanner state="bad" title="Invalid authorization policy">
					{rules.length ? 'Fix the highlighted authorization rules before saving.' : errors[0]}
				</StatusBanner>
			) : null}
		</form>
	);
}

export function AuthorizationRules(props: {
	rules: AuthzRule[];
	errors: Record<number, string>;
	newRuleExpression?: string;
	onChange: (rules: AuthzRule[]) => void;
}) {
	const { rules, errors } = props;
	const [editingIndex, setEditingIndex] = useState<number | null>(() => (rules.length ? 0 : null));
	const rows = useRowKeys(rules.length);

	function addRule() {
		props.onChange([...rules, { effect: 'allow', expression: props.newRuleExpression ?? '' }]);
		setEditingIndex(rules.length);
	}

	function updateRule(index: number, patch: Partial<AuthzRule>) {
		props.onChange(rules.map((rule, i) => (i === index ? { ...rule, ...patch } : rule)));
	}

	function removeRule(index: number) {
		rows.remove(index);
		props.onChange(rules.filter((_, i) => i !== index));
		setEditingIndex(current => {
			if (current === null || current === index) return null;
			return current > index ? current - 1 : current;
		});
	}

	if (rules.length === 0) {
		return (
			<EmptyState
				title="No authorization rules"
				description="Add a CEL expression to start authorizing requests."
				action={
					<Button type="primary" icon={<Plus size={16} />} onClick={addRule}>
						Add rule
					</Button>
				}
			/>
		);
	}
	return (
		<>
			<div className="authz-rule-toolbar">
				<div>
					<strong>
						{rules.length} {rules.length === 1 ? 'rule' : 'rules'}
					</strong>
					<small>Each CEL expression is saved under allow, deny, or require.</small>
				</div>
				<Button icon={<Plus size={16} />} onClick={addRule}>
					Add rule
				</Button>
			</div>

			<div className="authz-rule-list">
				{rules.map((rule, index) => {
					const editing = editingIndex === index;
					return (
						<section
							className={errors[index] ? 'authz-rule-card invalid' : 'authz-rule-card'}
							key={rows.keys[index]}
						>
							<div className="authz-rule-header">
								<div>
									<div className="authz-rule-title">
										<strong>Rule {index + 1}</strong>
										<Tag className={`authz-effect ${rule.effect}`} color={effectColor[rule.effect]}>
											{rule.effect}
										</Tag>
									</div>
									{!editing ? <code>{rule.expression.trim() || 'Empty rule'}</code> : null}
								</div>
								<div className="row-actions">
									<div className="authz-effect-select">
										<EnumSelector
											ariaLabel={`Rule ${index + 1} effect`}
											value={rule.effect}
											options={effectOptions}
											onChange={value => updateRule(index, { effect: value })}
										/>
									</div>
									<Button
										className="table-action"
										size="small"
										icon={<Pencil size={14} />}
										onClick={() => setEditingIndex(editing ? null : index)}
									>
										{editing ? 'Done' : 'Edit'}
									</Button>
									<ButtonLink
										className="table-action"
										size="small"
										icon={<Braces size={14} />}
										to="/cel"
										onClick={() =>
											localStorage.setItem(celPlaygroundExpressionKey, rule.expression)
										}
									>
										Playground
									</ButtonLink>
									<Button
										className="table-action danger"
										size="small"
										icon={<Trash2 size={14} />}
										onClick={() => removeRule(index)}
									>
										Delete
									</Button>
								</div>
							</div>
							{editing ? (
								<div className={errors[index] ? 'editor-wrap mini invalid' : 'editor-wrap mini'}>
									<AuthorizationRuleEditor
										value={rule.expression}
										onChange={value => updateRule(index, { expression: value })}
									/>
								</div>
							) : null}
							{errors[index] ? <small className="field-error">{errors[index]}</small> : null}
						</section>
					);
				})}
			</div>
		</>
	);
}

export function pendingCelExpression() {
	const expression = localStorage.getItem(celPlaygroundExpressionKey);
	if (expression !== null) localStorage.removeItem(celPlaygroundExpressionKey);
	return expression;
}

function AuthorizationRuleEditor(props: { value: string; onChange: (value: string) => void }) {
	const [focusedOnRequest] = useState(() => document.activeElement);
	return <AuthorizationRuleMonaco {...props} focusedOnRequest={focusedOnRequest} />;
}

export function initialRules(authorization: AuthorizationDraft | null | undefined): AuthzRule[] {
	if (!authorization || typeof authorization !== 'object') return [];
	const loose = authorization as {
		rules?:
			| Array<string | { allow?: string; deny?: string; require?: string }>
			| { allow?: string[]; deny?: string[]; require?: string[] };
	};
	if (Array.isArray(loose.rules)) {
		return loose.rules.map(rule => {
			if (typeof rule === 'string') return { effect: 'allow', expression: rule };
			if (rule.deny !== undefined) return { effect: 'deny', expression: rule.deny };
			if (rule.require !== undefined) return { effect: 'require', expression: rule.require };
			return { effect: 'allow', expression: rule.allow ?? '' };
		});
	}
	const grouped = loose.rules && typeof loose.rules === 'object' ? loose.rules : {};
	return [
		...(grouped.deny ?? []).map(expression => ({
			effect: 'deny' as const,
			expression
		})),
		...(grouped.allow ?? []).map(expression => ({
			effect: 'allow' as const,
			expression
		})),
		...(grouped.require ?? []).map(expression => ({
			effect: 'require' as const,
			expression
		}))
	];
}

export function buildAuthorization(rules: AuthzRule[]) {
	return {
		rules: rules
			.map(rule => ({
				effect: rule.effect,
				expression: rule.expression.trim()
			}))
			.filter(rule => rule.expression)
			.map(rule =>
				rule.effect === 'allow'
					? { allow: rule.expression }
					: rule.effect === 'deny'
						? { deny: rule.expression }
						: { require: rule.expression }
			)
	};
}

export function validateRules(rules: AuthzRule[]) {
	const errors: Record<number, string> = {};
	if (rules.length === 0) {
		errors[0] = 'At least one authorization rule is required.';
		return errors;
	}
	const seen = new Set<string>();
	rules.forEach((rule, index) => {
		const trimmed = rule.expression.trim();
		if (!trimmed) {
			errors[index] = 'Rule expression is required.';
			return;
		}
		if (seen.has(trimmed)) {
			errors[index] = 'Duplicate rule expression.';
			return;
		}
		seen.add(trimmed);
	});
	return errors;
}
