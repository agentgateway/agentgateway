export const enTools = {
	cel: {
		description: 'Evaluate policy expressions against a sample or custom request.',
		errorTitle: 'CEL error',
		evaluate: 'Evaluate',
		evaluationFailed: 'Evaluation failed',
		expression: 'Expression',
		reference: 'CEL reference',
		requestContextYaml: 'Request context YAML',
		result: 'Result',
		resultDescription: 'YAML value returned by CEL evaluation.'
	},
	rawConfig: {
		apiUnavailable: 'Configuration API unavailable',
		database: {
			columns: {
				id: 'ID',
				kind: 'Kind',
				revision: 'Revision',
				updated: 'Updated',
				value: 'Value'
			},
			deleteConfirmAction: 'Delete resource',
			deleteConfirmBody: 'Delete {{kind}}/{{id}}? This cannot be undone.',
			deleteConfirmTitle: 'Delete database resource?',
			deleteFailed: 'Delete failed',
			deleteResource: 'Delete database resource',
			empty: 'No database resources',
			hideJson: 'Hide JSON',
			loading: 'Loading database resources',
			unavailable: 'Configuration database unavailable',
			viewJson: 'View JSON'
		},
		databaseDescription: 'Inspect configuration resources stored in the database.',
		detectingMode: 'Detecting configuration mode',
		diffTitle: 'Raw configuration diff',
		download: 'Download',
		fileDescription: 'Edit the full gateway YAML.',
		invalidYaml: 'Invalid configuration YAML.',
		loadingEditor: 'Loading editor...',
		mustBeYamlObject: 'Configuration must be a YAML object.',
		saved: 'Configuration saved',
		tabs: {
			database: 'Database',
			file: 'File'
		}
	},
	settings: {
		observability: {
			description: 'Configure tracing and access logs for all traffic.',
			frontendPoliciesSection: 'Frontend policies',
			yamlDescription: 'Read-only view of frontend policies.'
		},
		ui: {
			accessPoliciesSection: 'UI access policies',
			addTrafficGatewayHint: 'Add a traffic gateway to serve the UI outside the admin interface.',
			configUnavailable: 'Configuration unavailable',
			confirmAdminOnly:
				'The UI will only be reachable on the admin interface, which listens on localhost by default and may not be reachable when running in a container.',
			confirmChangeTitle: 'Change UI gateway?',
			confirmNewGateway: 'The UI will be served on {{gateway}} instead.',
			confirmRemovedFromGateway:
				'The UI will no longer be served on {{gateway}}. If you are accessing the UI through that gateway, you will lose access to this page.',
			description: 'Expose the UI on a traffic gateway and configure policies that protect the UI.',
			diffTitle: 'UI gateway config diff',
			gatewayAllListeners: '{{name}} (all listeners)',
			gatewayPort: 'Port {{port}}',
			gatewaysForbidden: 'Gateways are hidden: you do not have access to list traffic gateways.',
			policiesDisabledReason: 'UI policies require the UI to be exposed on a gateway.',
			publicGateway: 'Public gateway',
			publicGatewayAriaLabel: 'Public UI gateway',
			publicGatewayDescription:
				'Serve the UI on a traffic gateway in addition to the admin interface.',
			saveGateway: 'Save UI gateway',
			yamlDescription:
				'Read-only view of UI policies, including database-backed resources in hybrid mode.'
		}
	}
} as const;
