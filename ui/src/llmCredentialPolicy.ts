import type { LlmPolicy } from '@/types';

const identityVariable = /\b(jwt|apiKey|basicAuth)\./;
const negationOrTernary = /!(?!=)|\?|==\s*false\b|!=\s*true\b|\bfalse\s*==|\btrue\s*!=/;
const stringLiteral = /"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/g;

// The UI cannot evaluate CEL, so a rule counts as needing a credential when every `||` operand
// reads a variable that only exists after authentication. Negation, including a comparison with
// `false` or `true`, and ternaries can make such a rule pass without one, so those rules do not
// count. String literals are blanked first so their text is not read as code.
function needsIdentity(expression: unknown): boolean {
	if (typeof expression !== 'string') return false;
	const code = expression.replace(stringLiteral, '""');
	return (
		!negationOrTernary.test(code) &&
		code.split('||').every(operand => identityVariable.test(operand))
	);
}

type ExtAuthzEntry = { condition?: unknown; failureMode?: unknown };

// A conditional list is skipped when no entry matches, unless its last entry is a fallback, and
// `failureMode: allow` lets requests through while the authorization service is unavailable.
function extAuthzAlwaysDenies(extAuthz: NonNullable<LlmPolicy['extAuthz']>): boolean {
	const conditional = (extAuthz as { conditional?: ExtAuthzEntry[] }).conditional;
	const entries = Array.isArray(conditional) ? conditional : [extAuthz as ExtAuthzEntry];
	const last = entries.at(-1);
	return (
		last !== undefined && !last.condition && entries.every(entry => entry.failureMode !== 'allow')
	);
}

/** Whether LLM policies other than `apiKey` already refuse requests without a credential. */
export function llmRequiresCredential(policies: LlmPolicy | null | undefined): boolean {
	if (!policies) return false;
	if (policies.jwtAuth?.mode === 'strict' || policies.basicAuth?.mode === 'strict') return true;
	if (policies.oidc && policies.oidc.credentials !== 'permissive') return true;
	if (policies.extAuthz && extAuthzAlwaysDenies(policies.extAuthz)) return true;
	// Mirrors the gateway: every `require` rule must hold, and once an `allow` rule exists a
	// request matching none of them is denied. A plain string rule is an `allow` rule.
	const rules = policies.authorization?.rules ?? [];
	const allows = rules
		.map(rule => (typeof rule === 'string' ? rule : rule.allow))
		.filter(allow => allow !== undefined);
	return (
		rules.some(rule => typeof rule !== 'string' && needsIdentity(rule.require)) ||
		(allows.length > 0 && allows.every(needsIdentity))
	);
}
