package deployer

import (
	"k8s.io/apimachinery/pkg/runtime"

	"github.com/agentgateway/agentgateway/controller/pkg/apiclient"
)

func NewGatewayDeployer(agwControllerName, agwGatewayClassName string, scheme *runtime.Scheme, client apiclient.Client, gwParams *GatewayParameters, opts ...Option) (*Deployer, error) {
	proxyTemplates, err := LoadAgentgatewayChart()
	if err != nil {
		return nil, err
	}
	return NewDeployerWithMultipleCharts(
		agwControllerName, agwGatewayClassName, scheme, client, proxyTemplates, gwParams, GatewayReleaseNameAndNamespace, opts...), nil
}
