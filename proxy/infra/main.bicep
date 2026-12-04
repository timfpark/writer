@description('Azure region for the Foundry AIServices resource (ADR 0016 targets eastus2).')
param location string = 'eastus2'

@description('Globally unique name and customSubDomainName for the Foundry AIServices account.')
param accountName string

@description('Microsoft Entra ID object ID of the signed-in developer principal.')
param principalId string

@description('Model deployments to create on the Foundry resource.')
param deployments array

// Built-in RBAC role definition IDs (ADR 0016):
// - Foundry User (formerly Azure AI User)
// - Cognitive Services OpenAI User
var foundryUserRoleId = '53ca6127-db72-4b80-b1b0-d745d6d5456d'
var openaiUserRoleId = '5e0bd9bd-7b93-4f28-af87-19fc36ad61bd'

resource foundryAccount 'Microsoft.CognitiveServices/accounts@2025-06-01' = {
  name: accountName
  location: location
  kind: 'AIServices'
  sku: {
    name: 'S0'
  }
  identity: {
    type: 'SystemAssigned'
  }
  properties: {
    customSubDomainName: accountName
    disableLocalAuth: true
    publicNetworkAccess: 'Enabled'
    allowProjectManagement: true
  }
}

resource foundryUserAssignment 'Microsoft.Authorization/roleAssignments@2022-04-01' = {
  name: guid(foundryAccount.id, principalId, foundryUserRoleId)
  scope: foundryAccount
  properties: {
    roleDefinitionId: subscriptionResourceId('Microsoft.Authorization/roleDefinitions', foundryUserRoleId)
    principalId: principalId
    principalType: 'User'
  }
}

resource openaiUserAssignment 'Microsoft.Authorization/roleAssignments@2022-04-01' = {
  name: guid(foundryAccount.id, principalId, openaiUserRoleId)
  scope: foundryAccount
  properties: {
    roleDefinitionId: subscriptionResourceId('Microsoft.Authorization/roleDefinitions', openaiUserRoleId)
    principalId: principalId
    principalType: 'User'
  }
}

// Azure Cognitive Services serializes deployment mutations per account.
@batchSize(1)
resource modelDeployments 'Microsoft.CognitiveServices/accounts/deployments@2025-06-01' = [
  for dep in deployments: {
    parent: foundryAccount
    name: dep.name
    sku: {
      name: dep.sku
      capacity: dep.capacity
    }
    properties: {
      model: {
        format: dep.format
        name: dep.modelName
        version: dep.version
      }
      versionUpgradeOption: 'NoAutoUpgrade'
    }
  }
]

output accountEndpoint string = foundryAccount.properties.endpoint
output openaiV1Base string = 'https://${accountName}.services.ai.azure.com/openai/v1'
output deployedModels array = [for (dep, i) in deployments: modelDeployments[i].name]
