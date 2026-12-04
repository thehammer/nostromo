// AUTO-GENERATED FILE - DO NOT EDIT MANUALLY
import Foundation
import JSONSchema
import OrderedJSON

/// A2UI v0.9 / v0.9.1 common types JSON Schema definitions.
public enum V09CommonTypesSchema {
  public static let baseURI = "https://a2ui.org/schemas/v0_9_1/common.json"

  public static func uri(for name: String) -> String {
    "\(baseURI)#/$defs/\(name)"
  }

  public static let document: JSONValue = parseEmbedded(rawDocument)

  public static let catalogFunctionStubDocument: JSONValue = parseEmbedded(
    catalogFunctionStubRawDocument
  )

  private static func parseEmbedded(_ raw: String) -> JSONValue {
    do {
      return try JSONValue.parse(raw)
    } catch {
      assertionFailure("Failed to parse embedded V09CommonTypesSchema document: \(error)")
      return .object([:])
    }
  }

  private static let catalogFunctionStubRawDocument = """
    {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "$id": "https://a2ui.org/schemas/v0_9_1/catalog.json",
      "$defs": {
        "anyFunction": {
          "type": "object",
          "properties": {
            "call": { "type": "string" },
            "args": { "type": "object" },
            "returnType": { "type": "string" }
          },
          "required": ["call"],
          "additionalProperties": false
        },
        "anyComponent": {
          "type": "object"
        },
        "theme": {
          "type": "object"
        }
      }
    }
    """

  private static let rawDocument = """
    {
      "$defs" : {
        "AccessibilityAttributes" : {
          "description" : "Attributes to enhance accessibility when using assistive technologies like screen readers.",
          "properties" : {
            "description" : {
              "$ref" : "#/$defs/DynamicString",
              "description" : "Additional information provided by assistive technologies about an element such as instructions, format requirements, or result of an action. For example, a mute button might have a label of 'Mute' and a description of 'Silences notifications about this conversation'."
            },
            "label" : {
              "$ref" : "#/$defs/DynamicString",
              "description" : "A short string, typically 1 to 3 words, used by assistive technologies to convey the purpose or intent of an element. For example, an input field might have an accessible label of 'User ID' or a button might be labeled 'Submit'."
            }
          },
          "type" : "object"
        },
        "Action" : {
          "description" : "Defines an interaction handler that can either trigger a server-side event or execute a local client-side function.",
          "oneOf" : [
            {
              "additionalProperties" : false,
              "description" : "Triggers a server-side event.",
              "properties" : {
                "event" : {
                  "additionalProperties" : false,
                  "description" : "The event to dispatch to the server.",
                  "properties" : {
                    "context" : {
                      "additionalProperties" : {
                        "$ref" : "#/$defs/DynamicValue"
                      },
                      "description" : "A JSON object containing the key-value pairs for the action context. Values can be literals or paths. Use literal values unless the value must be dynamically bound to the data model. Do NOT use paths for static IDs.",
                      "type" : "object"
                    },
                    "name" : {
                      "description" : "The name of the action to be dispatched to the server.",
                      "type" : "string"
                    }
                  },
                  "required" : [
                    "name"
                  ],
                  "type" : "object"
                }
              },
              "required" : [
                "event"
              ],
              "type" : "object"
            },
            {
              "additionalProperties" : false,
              "description" : "Executes a local client-side function.",
              "properties" : {
                "functionCall" : {
                  "$ref" : "#/$defs/FunctionCall"
                }
              },
              "required" : [
                "functionCall"
              ],
              "type" : "object"
            }
          ]
        },
        "Checkable" : {
          "description" : "Properties for components that support client-side checks.",
          "properties" : {
            "checks" : {
              "description" : "A list of checks to perform. These are function calls that must return a boolean indicating validity.",
              "items" : {
                "$ref" : "#/$defs/CheckRule"
              },
              "type" : "array"
            }
          },
          "type" : "object"
        },
        "CheckRule" : {
          "additionalProperties" : false,
          "description" : "A single validation rule applied to an input component.",
          "properties" : {
            "condition" : {
              "$ref" : "#/$defs/DynamicBoolean"
            },
            "message" : {
              "description" : "The error message to display if the check fails.",
              "type" : "string"
            }
          },
          "required" : [
            "condition",
            "message"
          ],
          "type" : "object"
        },
        "ChildList" : {
          "oneOf" : [
            {
              "description" : "A static list of child component IDs.",
              "items" : {
                "$ref" : "#/$defs/ComponentId"
              },
              "type" : "array"
            },
            {
              "additionalProperties" : false,
              "description" : "A template for generating a dynamic list of children from a data model list. The `componentId` is the component to use as a template.",
              "properties" : {
                "componentId" : {
                  "$ref" : "#/$defs/ComponentId"
                },
                "path" : {
                  "description" : "The path to the list of component property objects in the data model.",
                  "type" : "string"
                }
              },
              "required" : [
                "componentId",
                "path"
              ],
              "type" : "object"
            }
          ]
        },
        "ComponentCommon" : {
          "properties" : {
            "accessibility" : {
              "$ref" : "#/$defs/AccessibilityAttributes"
            },
            "id" : {
              "$ref" : "#/$defs/ComponentId"
            }
          },
          "required" : [
            "id"
          ],
          "type" : "object"
        },
        "ComponentId" : {
          "description" : "The unique identifier for a component, used for both definitions and references within the same surface.",
          "type" : "string"
        },
        "DataBinding" : {
          "additionalProperties" : false,
          "properties" : {
            "path" : {
              "description" : "A JSON Pointer path to a value in the data model.",
              "type" : "string"
            }
          },
          "required" : [
            "path"
          ],
          "type" : "object"
        },
        "DynamicBoolean" : {
          "description" : "A boolean value that can be a literal, a path, or a function call returning a boolean.",
          "oneOf" : [
            {
              "type" : "boolean"
            },
            {
              "$ref" : "#/$defs/DataBinding"
            },
            {
              "allOf" : [
                {
                  "$ref" : "#/$defs/FunctionCall"
                },
                {
                  "properties" : {
                    "returnType" : {
                      "const" : "boolean"
                    }
                  }
                }
              ]
            }
          ]
        },
        "DynamicNumber" : {
          "description" : "Represents a value that can be either a literal number, a path to a number in the data model, or a function call returning a number.",
          "oneOf" : [
            {
              "type" : "number"
            },
            {
              "$ref" : "#/$defs/DataBinding"
            },
            {
              "allOf" : [
                {
                  "$ref" : "#/$defs/FunctionCall"
                },
                {
                  "properties" : {
                    "returnType" : {
                      "const" : "number"
                    }
                  }
                }
              ]
            }
          ]
        },
        "DynamicString" : {
          "description" : "Represents a string",
          "oneOf" : [
            {
              "type" : "string"
            },
            {
              "$ref" : "#/$defs/DataBinding"
            },
            {
              "allOf" : [
                {
                  "$ref" : "#/$defs/FunctionCall"
                },
                {
                  "properties" : {
                    "returnType" : {
                      "const" : "string"
                    }
                  }
                }
              ]
            }
          ]
        },
        "DynamicStringList" : {
          "description" : "Represents a value that can be either a literal array of strings, a path to a string array in the data model, or a function call returning a string array.",
          "oneOf" : [
            {
              "items" : {
                "type" : "string"
              },
              "type" : "array"
            },
            {
              "$ref" : "#/$defs/DataBinding"
            },
            {
              "allOf" : [
                {
                  "$ref" : "#/$defs/FunctionCall"
                },
                {
                  "properties" : {
                    "returnType" : {
                      "const" : "array"
                    }
                  }
                }
              ]
            }
          ]
        },
        "DynamicValue" : {
          "description" : "A value that can be a literal, a path, or a function call returning any type.",
          "oneOf" : [
            {
              "type" : "string"
            },
            {
              "type" : "number"
            },
            {
              "type" : "boolean"
            },
            {
              "type" : "array"
            },
            {
              "$ref" : "#/$defs/DataBinding"
            },
            {
              "$ref" : "#/$defs/FunctionCall"
            }
          ]
        },
        "FunctionCall" : {
          "description" : "Invokes a named function on the client.",
          "oneOf" : [
            {
              "$ref" : "catalog.json#/$defs/anyFunction"
            }
          ],
          "properties" : {
            "args" : {
              "additionalProperties" : {
                "anyOf" : [
                  {
                    "$ref" : "#/$defs/DynamicValue"
                  },
                  {
                    "description" : "A literal object argument (e.g. configuration).",
                    "type" : "object"
                  }
                ]
              },
              "description" : "Arguments passed to the function.",
              "type" : "object"
            },
            "call" : {
              "description" : "The name of the function to call.",
              "type" : "string"
            },
            "returnType" : {
              "default" : "boolean",
              "description" : "The expected return type of the function call.",
              "enum" : [
                "string",
                "number",
                "boolean",
                "array",
                "object",
                "any",
                "void"
              ],
              "type" : "string"
            }
          },
          "required" : [
            "call"
          ],
          "type" : "object"
        }
      },
      "$id" : "https://a2ui.org/schemas/v0_9_1/common.json",
      "$schema" : "https://json-schema.org/draft/2020-12/schema",
      "description" : "Common type definitions used across A2UI schemas.",
      "title" : "A2UI Common Types"
    }
    """
}

/// A2UI v0.9 / v0.9.1 server-to-client message JSON Schema.
public enum V09ServerToClientSchema {
  public static let schemaURI = "https://a2ui.org/specification/v0_9/server_to_client.json"

  public static let document: JSONValue = parseEmbedded(rawDocument)

  private static func parseEmbedded(_ raw: String) -> JSONValue {
    do {
      return try JSONValue.parse(raw)
    } catch {
      assertionFailure("Failed to parse embedded V09ServerToClientSchema document: \(error)")
      return .object([:])
    }
  }

  private static let rawDocument = """
    {
      "$defs" : {
        "CreateSurfaceMessage" : {
          "additionalProperties" : false,
          "properties" : {
            "createSurface" : {
              "additionalProperties" : false,
              "description" : "Signals the client to create a new surface and begin rendering it. It is an error to send 'createSurface' for a surfaceId that already exists without first deleting it. When this message is sent, the client will expect 'updateComponents' and/or 'updateDataModel' messages for the same surfaceId that define the component tree.",
              "properties" : {
                "catalogId" : {
                  "description" : "A string that uniquely identifies this catalog. It is recommended to prefix this with an internet domain that you own, to avoid conflicts e.g. mycompany.com:somecatalog'.",
                  "type" : "string"
                },
                "sendDataModel" : {
                  "description" : "If true, the client will send the full data model of this surface in the metadata of every A2A message sent to the server that created the surface. Defaults to false.",
                  "type" : "boolean"
                },
                "surfaceId" : {
                  "description" : "The unique identifier for the UI surface to be rendered.",
                  "type" : "string"
                },
                "theme" : {
                  "$ref" : "catalog.json#/$defs/theme",
                  "description" : "Theme parameters for the surface (e.g., {'primaryColor': '#FF0000'}). These must validate against the 'theme' schema defined in the catalog."
                }
              },
              "required" : [
                "surfaceId",
                "catalogId"
              ],
              "type" : "object"
            },
            "version" : {
              "enum" : [
                "v0.9",
                "v0.9.1"
              ]
            }
          },
          "required" : [
            "createSurface",
            "version"
          ],
          "type" : "object"
        },
        "DeleteSurfaceMessage" : {
          "additionalProperties" : false,
          "properties" : {
            "deleteSurface" : {
              "additionalProperties" : false,
              "description" : "Signals the client to delete the surface identified by 'surfaceId'. A createSurface message MUST have been previously sent for the 'surfaceId' in this message; the surface's catalog is the one specified by that createSurface.",
              "properties" : {
                "surfaceId" : {
                  "description" : "The unique identifier for the UI surface to be deleted.",
                  "type" : "string"
                }
              },
              "required" : [
                "surfaceId"
              ],
              "type" : "object"
            },
            "version" : {
              "enum" : [
                "v0.9",
                "v0.9.1"
              ]
            }
          },
          "required" : [
            "deleteSurface",
            "version"
          ],
          "type" : "object"
        },
        "UpdateComponentsMessage" : {
          "additionalProperties" : false,
          "properties" : {
            "updateComponents" : {
              "additionalProperties" : false,
              "description" : "Updates a surface with a new set of components. This message can be sent multiple times to update the component tree of an existing surface. One of the components in one of the components lists MUST have an 'id' of 'root' to serve as the root of the component tree. A createSurface message MUST have been previously sent for the 'surfaceId' in this message; the surface's catalog is the one specified by that createSurface.",
              "properties" : {
                "components" : {
                  "description" : "A list containing all UI components for the surface.",
                  "items" : {
                    "$ref" : "catalog.json#/$defs/anyComponent"
                  },
                  "minItems" : 1,
                  "type" : "array"
                },
                "surfaceId" : {
                  "description" : "The unique identifier for the UI surface to be updated.",
                  "type" : "string"
                }
              },
              "required" : [
                "surfaceId",
                "components"
              ],
              "type" : "object"
            },
            "version" : {
              "enum" : [
                "v0.9",
                "v0.9.1"
              ]
            }
          },
          "required" : [
            "updateComponents",
            "version"
          ],
          "type" : "object"
        },
        "UpdateDataModelMessage" : {
          "additionalProperties" : false,
          "properties" : {
            "updateDataModel" : {
              "additionalProperties" : false,
              "description" : "Updates the data model for an existing surface. This message can be sent multiple times to update the data model. A createSurface message MUST have been previously sent for the 'surfaceId' in this message; the surface's catalog is the one specified by that createSurface.",
              "properties" : {
                "path" : {
                  "description" : "An optional path to a location within the data model (e.g., '/user/name'). If omitted, or set to '/', refers to the entire data model.",
                  "type" : "string"
                },
                "surfaceId" : {
                  "description" : "The unique identifier for the UI surface this data model update applies to.",
                  "type" : "string"
                },
                "value" : {
                  "additionalProperties" : true,
                  "description" : "The data to be updated in the data model. If present, the value at 'path' is replaced (or created). If omitted, the key at 'path' is removed."
                }
              },
              "required" : [
                "surfaceId"
              ],
              "type" : "object"
            },
            "version" : {
              "enum" : [
                "v0.9",
                "v0.9.1"
              ]
            }
          },
          "required" : [
            "updateDataModel",
            "version"
          ],
          "type" : "object"
        }
      },
      "$id" : "https://a2ui.org/specification/v0_9/server_to_client.json",
      "$schema" : "https://json-schema.org/draft/2020-12/schema",
      "description" : "Describes a JSON payload for an A2UI message, which is used to dynamically construct and update user interfaces.",
      "oneOf" : [
        {
          "$ref" : "#/$defs/CreateSurfaceMessage"
        },
        {
          "$ref" : "#/$defs/UpdateComponentsMessage"
        },
        {
          "$ref" : "#/$defs/UpdateDataModelMessage"
        },
        {
          "$ref" : "#/$defs/DeleteSurfaceMessage"
        }
      ],
      "title" : "A2UI Message Schema",
      "type" : "object"
    }
    """
}

/// A2UI v0.9 / v0.9.1 client-to-server event JSON Schema.
public enum V09ClientToServerSchema {
  public static let schemaURI = "https://a2ui.org/specification/v0_9/client_to_server.json"

  public static let document: JSONValue = parseEmbedded(rawDocument)

  private static func parseEmbedded(_ raw: String) -> JSONValue {
    do {
      return try JSONValue.parse(raw)
    } catch {
      assertionFailure("Failed to parse embedded V09ClientToServerSchema document: \(error)")
      return .object([:])
    }
  }

  private static let rawDocument = """
    {
      "description" : "Describes a JSON payload for a client-to-server event message.",
      "maxProperties" : 2,
      "minProperties" : 2,
      "oneOf" : [
        {
          "required" : [
            "action",
            "version"
          ]
        },
        {
          "required" : [
            "error",
            "version"
          ]
        }
      ],
      "properties" : {
        "action" : {
          "description" : "Reports a user-initiated action from a component.",
          "properties" : {
            "context" : {
              "additionalProperties" : true,
              "description" : "A JSON object containing the key-value pairs from the component's action.event.context, after resolving all data bindings.",
              "type" : "object"
            },
            "name" : {
              "description" : "The name of the action, taken from the component's action.event.name property.",
              "type" : "string"
            },
            "sourceComponentId" : {
              "description" : "The id of the component that triggered the event.",
              "type" : "string"
            },
            "surfaceId" : {
              "description" : "The id of the surface where the event originated.",
              "type" : "string"
            },
            "timestamp" : {
              "description" : "An ISO 8601 timestamp of when the event occurred.",
              "format" : "date-time",
              "type" : "string"
            }
          },
          "required" : [
            "name",
            "surfaceId",
            "sourceComponentId",
            "timestamp",
            "context"
          ],
          "type" : "object"
        },
        "error" : {
          "description" : "Reports a client-side error.",
          "oneOf" : [
            {
              "additionalProperties" : false,
              "properties" : {
                "code" : {
                  "const" : "VALIDATION_FAILED"
                },
                "message" : {
                  "description" : "A short one or two sentence description of why validation failed.",
                  "type" : "string"
                },
                "path" : {
                  "description" : "The JSON pointer to the field that failed validation (e.g. '/components/0/text').",
                  "type" : "string"
                },
                "surfaceId" : {
                  "description" : "The id of the surface where the error occurred.",
                  "type" : "string"
                }
              },
              "required" : [
                "code",
                "path",
                "message",
                "surfaceId"
              ],
              "title" : "Validation Failed Error",
              "type" : "object"
            },
            {
              "additionalProperties" : true,
              "properties" : {
                "code" : {
                  "not" : {
                    "const" : "VALIDATION_FAILED"
                  }
                },
                "message" : {
                  "description" : "A short one or two sentence description of why the error occurred.",
                  "type" : "string"
                },
                "surfaceId" : {
                  "description" : "The id of the surface where the error occurred.",
                  "type" : "string"
                }
              },
              "required" : [
                "code",
                "surfaceId",
                "message"
              ],
              "title" : "Generic Error",
              "type" : "object"
            }
          ]
        },
        "version" : {
          "enum" : [
            "v0.9",
            "v0.9.1"
          ]
        }
      },
      "title" : "A2UI Client-to-Server Event Schema",
      "type" : "object"
    }
    """
}

/// A2UI v0.9 / v0.9.1 client capabilities JSON Schema.
public enum V09ClientCapabilitiesSchema {
  public static let schemaURI = "https://a2ui.org/specification/v0_9/client_capabilities.json"

  public static let document: JSONValue = parseEmbedded(rawDocument)

  private static func parseEmbedded(_ raw: String) -> JSONValue {
    do {
      return try JSONValue.parse(raw)
    } catch {
      assertionFailure("Failed to parse embedded V09ClientCapabilitiesSchema document: \(error)")
      return .object([:])
    }
  }

  private static let rawDocument = """
    {
      "$defs" : {
        "Catalog" : {
          "additionalProperties" : false,
          "description" : "A collection of component and function definitions.",
          "properties" : {
            "catalogId" : {
              "description" : "Unique identifier for this catalog.",
              "type" : "string"
            },
            "components" : {
              "additionalProperties" : {
                "$ref" : "https://json-schema.org/draft/2020-12/schema"
              },
              "description" : "Definitions for UI components supported by this catalog.",
              "type" : "object"
            },
            "functions" : {
              "description" : "Definitions for functions supported by this catalog.",
              "items" : {
                "$ref" : "#/$defs/FunctionDefinition"
              },
              "type" : "array"
            },
            "theme" : {
              "additionalProperties" : {
                "$ref" : "https://json-schema.org/draft/2020-12/schema"
              },
              "description" : "A schema that defines a catalog of A2UI theme properties. Each key is a theme property name (e.g. 'primaryColor'), and each value is the JSON schema for that property.",
              "title" : "A2UI Theme",
              "type" : "object"
            }
          },
          "required" : [
            "catalogId"
          ],
          "type" : "object"
        },
        "FunctionDefinition" : {
          "additionalProperties" : false,
          "description" : "Describes a function's interface.",
          "properties" : {
            "description" : {
              "description" : "A human-readable description of what the function does and how to use it.",
              "type" : "string"
            },
            "name" : {
              "description" : "The unique name of the function.",
              "type" : "string"
            },
            "parameters" : {
              "$ref" : "https://json-schema.org/draft/2020-12/schema",
              "description" : "A JSON Schema describing the expected arguments (args) for this function.",
              "type" : "object"
            },
            "returnType" : {
              "description" : "The type of value this function returns.",
              "enum" : [
                "string",
                "number",
                "boolean",
                "array",
                "object",
                "any",
                "void"
              ],
              "type" : "string"
            }
          },
          "required" : [
            "name",
            "parameters",
            "returnType"
          ],
          "type" : "object"
        }
      },
      "$id" : "https://a2ui.org/specification/v0_9/client_capabilities.json",
      "$schema" : "https://json-schema.org/draft/2020-12/schema",
      "description" : "A schema for the a2uiClientCapabilities object, which is sent from the client to the server as part of the A2A metadata to describe the client's UI rendering capabilities.",
      "properties" : {
        "v0.9" : {
          "description" : "The capabilities structure for version 0.9 of the A2UI protocol.",
          "properties" : {
            "inlineCatalogs" : {
              "description" : "An array of inline catalog definitions, which can contain both components and functions. This should only be provided if the agent declares 'acceptsInlineCatalogs: true' in its capabilities.",
              "items" : {
                "$ref" : "#/$defs/Catalog"
              },
              "type" : "array"
            },
            "supportedCatalogIds" : {
              "description" : "An array of string identifiers for each of the component and function catalogs supported by the client.",
              "items" : {
                "type" : "string"
              },
              "type" : "array"
            }
          },
          "required" : [
            "supportedCatalogIds"
          ],
          "type" : "object"
        }
      },
      "required" : [
        "v0.9"
      ],
      "title" : "A2UI Client Capabilities Schema",
      "type" : "object"
    }
    """
}

/// A2UI v1.0 common types JSON Schema definitions.
public enum V10CommonTypesSchema {
  public static let baseURI = "https://a2ui.org/specification/v1_0/common_types.json"

  public static func uri(for name: String) -> String {
    "\(baseURI)#/$defs/\(name)"
  }

  public static let document: JSONValue = parseEmbedded(rawDocument)

  public static let catalogFunctionStubDocument: JSONValue = parseEmbedded(
    catalogFunctionStubRawDocument
  )

  private static func parseEmbedded(_ raw: String) -> JSONValue {
    do {
      return try JSONValue.parse(raw)
    } catch {
      assertionFailure("Failed to parse embedded V10CommonTypesSchema document: \(error)")
      return .object([:])
    }
  }

  private static let catalogFunctionStubRawDocument = """
    {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "$id": "https://a2ui.org/specification/v1_0/catalog.json",
      "$defs": {
        "anyFunction": {
          "type": "object",
          "not": {
            "properties": {
              "@call": { "const": "@index" }
            },
            "required": ["@call"]
          },
          "properties": {
            "@call": { "type": "string" },
            "catalogId": { "type": "string" },
            "args": {
              "type": "object",
              "additionalProperties": {
                "$ref": "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicValue"
              }
            }
          },
          "required": ["@call"]
        },
        "anyComponent": {
          "type": "object"
        }
      }
    }
    """

  private static let rawDocument = """
    {
      "$defs" : {
        "AccessibilityAttributes" : {
          "additionalProperties" : false,
          "description" : "Attributes to enhance accessibility when using assistive technologies like screen readers or model understanding.",
          "properties" : {
            "description" : {
              "$ref" : "#/$defs/DynamicString",
              "description" : "Additional information provided by assistive technologies about an element such as instructions, format requirements, or result of an action. For example, a mute button might have a label of 'Mute' and a description of 'Silences notifications about this conversation'."
            },
            "hidden" : {
              "$ref" : "#/$defs/DynamicBoolean",
              "description" : "Hides the element and its children from assistive technologies when true. Default is false."
            },
            "label" : {
              "$ref" : "#/$defs/DynamicString",
              "description" : "A short string, typically 1 to 3 words, used by assistive technologies to convey the purpose or intent of an element. For example, an input field might have an accessible label of 'User ID' or a button might be labeled 'Submit'."
            },
            "live" : {
              "default" : "off",
              "description" : "Controls screen reader announcements for dynamic updates (WAI-ARIA aria-live). 'polite' waits for user pause; 'assertive' interrupts immediately for alerts.",
              "enum" : [
                "off",
                "polite",
                "assertive"
              ],
              "type" : "string"
            }
          },
          "type" : "object"
        },
        "Action" : {
          "description" : "Defines an interaction handler that can either trigger an agent-side event or execute a local renderer-side function.",
          "oneOf" : [
            {
              "additionalProperties" : false,
              "description" : "Triggers an agent-side event.",
              "properties" : {
                "event" : {
                  "additionalProperties" : false,
                  "description" : "The event to dispatch to the agent.",
                  "properties" : {
                    "context" : {
                      "additionalProperties" : {
                        "$ref" : "#/$defs/DynamicValue"
                      },
                      "description" : "A JSON object containing the key-value pairs for the action context. Values can be literals or paths. Use literal values unless the value must be dynamically bound to the data model. Do NOT use paths for static IDs.",
                      "type" : "object"
                    },
                    "name" : {
                      "description" : "The name of the action to be dispatched to the agent.",
                      "type" : "string"
                    },
                    "userMessage" : {
                      "$ref" : "#/$defs/DynamicString",
                      "description" : "An optional human-readable message describing the action performed by the user, resolved by the renderer and included in the outbound action message."
                    }
                  },
                  "required" : [
                    "name"
                  ],
                  "type" : "object"
                }
              },
              "required" : [
                "event"
              ],
              "type" : "object"
            },
            {
              "additionalProperties" : false,
              "description" : "Executes a renderer or agent-side function.",
              "properties" : {
                "functionCall" : {
                  "$ref" : "#/$defs/FunctionCall"
                }
              },
              "required" : [
                "functionCall"
              ],
              "type" : "object"
            }
          ]
        },
        "CallId" : {
          "description" : "The unique identifier for a function call.",
          "type" : "string"
        },
        "Checkable" : {
          "description" : "Properties for components that support renderer-side checks.",
          "properties" : {
            "@checks" : {
              "description" : "A list of validation check rules to perform on the component.",
              "items" : {
                "$ref" : "#/$defs/CheckRule"
              },
              "type" : "array"
            }
          },
          "type" : "object"
        },
        "CheckRule" : {
          "additionalProperties" : false,
          "description" : "A single validation check rule applied to an input component. The condition function or path evaluates to a structured validation result object or a boolean (which is coerced to a validation result object).",
          "properties" : {
            "condition" : {
              "description" : "Path or function call evaluating to a structured validation result object or a boolean.",
              "oneOf" : [
                {
                  "$ref" : "#/$defs/DataBinding"
                },
                {
                  "$ref" : "#/$defs/FunctionCall"
                }
              ]
            },
            "message" : {
              "description" : "Optional fallback error message.",
              "type" : "string"
            }
          },
          "required" : [
            "condition"
          ],
          "type" : "object"
        },
        "Child" : {
          "$ref" : "#/$defs/ComponentId",
          "description" : "A reference to a single child component ID."
        },
        "ChildList" : {
          "oneOf" : [
            {
              "description" : "A static list of child component IDs.",
              "items" : {
                "$ref" : "#/$defs/ComponentId"
              },
              "type" : "array"
            },
            {
              "additionalProperties" : false,
              "description" : "A template for generating a dynamic list of children from a data model list. The `componentId` is the component to use as a template.",
              "properties" : {
                "componentId" : {
                  "$ref" : "#/$defs/ComponentId"
                },
                "path" : {
                  "description" : "The path to the list of component property objects in the data model.",
                  "type" : "string"
                }
              },
              "required" : [
                "componentId",
                "path"
              ],
              "type" : "object"
            }
          ]
        },
        "ComponentCommon" : {
          "properties" : {
            "@accessibility" : {
              "$ref" : "#/$defs/AccessibilityAttributes"
            },
            "@catalogId" : {
              "description" : "The catalog ID for this component, overriding any surface-level default catalogId.",
              "type" : "string"
            },
            "@metadata" : {
              "additionalProperties" : false,
              "description" : "Optional component-level metadata for vendor extensions.",
              "properties" : {
                "extensions" : {
                  "$ref" : "#/$defs/Extensions"
                }
              },
              "type" : "object"
            },
            "id" : {
              "$ref" : "#/$defs/ComponentId"
            }
          },
          "required" : [
            "id"
          ],
          "type" : "object"
        },
        "ComponentId" : {
          "description" : "The unique identifier for a component, used for both definitions and references within the same surface.",
          "type" : "string"
        },
        "DataBinding" : {
          "additionalProperties" : false,
          "properties" : {
            "@path" : {
              "description" : "A JSON Pointer path to a value in the data model.",
              "type" : "string"
            }
          },
          "required" : [
            "@path"
          ],
          "type" : "object"
        },
        "DynamicBoolean" : {
          "description" : "A boolean value that can be a literal, a path, or a function call returning a boolean or a validation result object (coerced to its 'valid' boolean).",
          "oneOf" : [
            {
              "type" : "boolean"
            },
            {
              "$ref" : "#/$defs/DataBinding"
            },
            {
              "$ref" : "#/$defs/FunctionCall"
            }
          ]
        },
        "DynamicNumber" : {
          "description" : "Represents a value that can be either a literal number, a path to a number in the data model, or a function call returning a number.",
          "oneOf" : [
            {
              "type" : "number"
            },
            {
              "$ref" : "#/$defs/DataBinding"
            },
            {
              "$ref" : "#/$defs/FunctionCall"
            }
          ]
        },
        "DynamicString" : {
          "description" : "Represents a string",
          "oneOf" : [
            {
              "type" : "string"
            },
            {
              "$ref" : "#/$defs/DataBinding"
            },
            {
              "$ref" : "#/$defs/FunctionCall"
            }
          ]
        },
        "DynamicStringList" : {
          "description" : "Represents a value that can be either a literal array of strings, a path to a string array in the data model, or a function call returning a string array.",
          "oneOf" : [
            {
              "items" : {
                "type" : "string"
              },
              "type" : "array"
            },
            {
              "$ref" : "#/$defs/DataBinding"
            },
            {
              "$ref" : "#/$defs/FunctionCall"
            }
          ]
        },
        "DynamicValue" : {
          "description" : "A value that can be a literal, a path, or a function call returning any type.",
          "oneOf" : [
            {
              "type" : "string"
            },
            {
              "type" : "number"
            },
            {
              "type" : "boolean"
            },
            {
              "type" : "array"
            },
            {
              "not" : {
                "anyOf" : [
                  {
                    "required" : [
                      "@path"
                    ]
                  },
                  {
                    "required" : [
                      "@call"
                    ]
                  }
                ]
              },
              "propertyNames" : {
                "not" : {
                  "pattern" : "^@([^@]|$)"
                }
              },
              "type" : "object"
            },
            {
              "$ref" : "#/$defs/DataBinding"
            },
            {
              "$ref" : "#/$defs/FunctionCall"
            }
          ]
        },
        "Extensions" : {
          "additionalProperties" : false,
          "description" : "Optional extension metadata. Keys MUST be Unicode identifiers (UAX #31). Keys starting with 'a2ui_' are reserved for official extensions.",
          "patternProperties" : {
            "^[\\\\p{XID_Start}_][\\\\p{XID_Continue}]*$" : {
    
            }
          },
          "type" : "object"
        },
        "FunctionCall" : {
          "allOf" : [
            {
              "$ref" : "#/$defs/FunctionCommon"
            },
            {
              "oneOf" : [
                {
                  "$ref" : "catalog.json#/$defs/anyFunction"
                },
                {
                  "$ref" : "#/$defs/IndexSystemFunction"
                }
              ]
            }
          ],
          "description" : "Invokes a named function, combining common function properties with the catalog function definition.",
          "type" : "object",
          "unevaluatedProperties" : false
        },
        "FunctionCommon" : {
          "description" : "Baseline envelope properties common to all function calls. Function-specific argument schemas ('args') are defined individually by each function in the active catalog.",
          "properties" : {
            "@call" : {
              "description" : "The name of the function to call.",
              "type" : "string"
            },
            "catalogId" : {
              "description" : "The catalog ID for this function, overriding any surface-level default catalogId.",
              "type" : "string"
            }
          },
          "required" : [
            "@call"
          ],
          "type" : "object"
        },
        "FunctionResponse" : {
          "additionalProperties" : false,
          "description" : "The return response matching a callAgentFunction or callRendererFunction invocation.",
          "oneOf" : [
            {
              "required" : [
                "value"
              ]
            },
            {
              "required" : [
                "error"
              ]
            }
          ],
          "properties" : {
            "error" : {
              "additionalProperties" : false,
              "description" : "An error object indicating failure of the function execution.",
              "properties" : {
                "code" : {
                  "type" : "string"
                },
                "message" : {
                  "type" : "string"
                }
              },
              "required" : [
                "code",
                "message"
              ],
              "type" : "object"
            },
            "functionCallId" : {
              "$ref" : "#/$defs/CallId",
              "description" : "The unique ID matching the initiating function call."
            },
            "value" : {
              "description" : "The return value of the function."
            }
          },
          "required" : [
            "functionCallId"
          ],
          "type" : "object"
        },
        "IndexSystemFunction" : {
          "description" : "Returns the 0-based index of the current item when rendering a dynamic list from a template. This function MUST ONLY be available when evaluating template items within a list context.",
          "properties" : {
            "@call" : {
              "const" : "@index"
            },
            "args" : {
              "properties" : {
                "offset" : {
                  "$ref" : "#/$defs/DynamicNumber",
                  "default" : 0,
                  "description" : "Optional. An offset to add to the 0-based index (e.g., 1 for 1-based indexing). Defaults to 0."
                }
              },
              "type" : "object",
              "unevaluatedProperties" : false
            }
          },
          "required" : [
            "@call"
          ],
          "returnType" : "number",
          "type" : "object",
          "unevaluatedProperties" : false
        },
        "Surface" : {
          "additionalProperties" : false,
          "allowedParents" : [
    
          ],
          "description" : "The reserved canonical container component representing an A2UI surface. The Surface component is immutable and always has 'child': 'root'.",
          "properties" : {
            "child" : {
              "const" : "root"
            },
            "component" : {
              "const" : "Surface"
            }
          },
          "title" : "Surface Container Component",
          "type" : "object"
        }
      },
      "$id" : "https://a2ui.org/specification/v1_0/common_types.json",
      "$schema" : "https://json-schema.org/draft/2020-12/schema",
      "description" : "Common type definitions used across A2UI schemas.",
      "title" : "A2UI Common Types"
    }
    """
}

/// A2UI v1.0 catalog definition JSON Schema.
public enum V10CatalogDefinitionSchema {
  public static let schemaURI = "https://a2ui.org/specification/v1_0/catalog_definition.json"

  public static let document: JSONValue = parseEmbedded(rawDocument)

  private static func parseEmbedded(_ raw: String) -> JSONValue {
    do {
      return try JSONValue.parse(raw)
    } catch {
      assertionFailure("Failed to parse embedded V10CatalogDefinitionSchema document: \(error)")
      return .object([:])
    }
  }

  private static let rawDocument = """
    {
      "$defs" : {
        "ComponentDefinition" : {
          "allOf" : [
            {
              "$ref" : "https://json-schema.org/draft/2020-12/schema"
            },
            {
              "not" : {
                "anyOf" : [
                  {
                    "required" : [
                      "anyOf"
                    ]
                  },
                  {
                    "required" : [
                      "oneOf"
                    ]
                  }
                ]
              },
              "properties" : {
                "allowedChildren" : {
                  "description" : "The list of child component type names allowed inside this container or slot. If omitted, all child component types are allowed.",
                  "items" : {
                    "type" : "string"
                  },
                  "type" : "array",
                  "uniqueItems" : true
                },
                "allowedParents" : {
                  "description" : "The list of parent component type names that can contain this component type. If omitted, all parent component types are allowed. To restrict a component so it can appear only as the top-level component (id='root') of a surface, set \\"allowedParents\\": [\\"Surface\\"]. To allow a component as either the top-level component of a surface or a child of a specific container, specify both (e.g., \\"allowedParents\\": [\\"Surface\\", \\"CanvasContainer\\"]).",
                  "items" : {
                    "type" : "string"
                  },
                  "type" : "array",
                  "uniqueItems" : true
                },
                "metadata" : {
                  "additionalProperties" : false,
                  "description" : "Optional static metadata.",
                  "properties" : {
                    "extensions" : {
                      "$ref" : "common_types.json#/$defs/Extensions"
                    }
                  },
                  "type" : "object"
                }
              },
              "type" : "object"
            }
          ],
          "description" : "Describes a component's validation schema and composition constraints.",
          "type" : "object"
        },
        "FunctionCallValidationSchema" : {
          "description" : "JSON Schema structure that validates a wire-level FunctionCall object.",
          "properties" : {
            "description" : {
              "type" : "string"
            },
            "properties" : {
              "additionalProperties" : false,
              "properties" : {
                "@call" : {
                  "properties" : {
                    "const" : {
                      "type" : "string"
                    }
                  },
                  "required" : [
                    "const"
                  ],
                  "type" : "object"
                },
                "args" : {
                  "$ref" : "https://json-schema.org/draft/2020-12/schema",
                  "description" : "A JSON Schema describing the expected arguments (args) for this function.",
                  "type" : "object"
                }
              },
              "required" : [
                "@call"
              ],
              "type" : "object"
            },
            "required" : {
              "contains" : {
                "const" : "@call"
              },
              "items" : {
                "type" : "string"
              },
              "type" : "array"
            },
            "type" : {
              "const" : "object"
            }
          },
          "required" : [
            "type",
            "properties",
            "required"
          ],
          "type" : "object"
        },
        "FunctionDefinition" : {
          "allOf" : [
            {
              "$ref" : "#/$defs/FunctionCallValidationSchema"
            },
            {
              "properties" : {
                "allowedCallers" : {
                  "default" : "rendererOnly",
                  "description" : "Specifies which roles are authorized to invoke this function.",
                  "enum" : [
                    "rendererOnly",
                    "agentOnly",
                    "rendererOrAgent"
                  ],
                  "type" : "string"
                },
                "requiresUserActivation" : {
                  "default" : false,
                  "description" : "Specifies whether this function requires a user activation context to execute.",
                  "type" : "boolean"
                },
                "returnType" : {
                  "description" : "The type of value this function returns.",
                  "enum" : [
                    "string",
                    "number",
                    "boolean",
                    "array",
                    "object",
                    "validationResult",
                    "any",
                    "void"
                  ],
                  "type" : "string"
                }
              },
              "required" : [
                "returnType"
              ],
              "type" : "object"
            },
            {
              "if" : {
                "properties" : {
                  "requiresUserActivation" : {
                    "const" : true
                  }
                },
                "required" : [
                  "requiresUserActivation"
                ]
              },
              "then" : {
                "properties" : {
                  "allowedCallers" : {
                    "enum" : [
                      "rendererOnly"
                    ]
                  }
                }
              }
            }
          ],
          "description" : "Describes a function's validation schema and interface metadata.",
          "type" : "object",
          "unevaluatedProperties" : false
        },
        "LeafDefinition" : {
          "allOf" : [
            {
              "$ref" : "https://json-schema.org/draft/2020-12/schema"
            },
            {
              "not" : {
                "anyOf" : [
                  {
                    "properties" : {
                      "properties" : {
                        "properties" : {
                          "component" : {
                            "required" : [
                              "const"
                            ],
                            "type" : "object"
                          }
                        },
                        "required" : [
                          "component"
                        ],
                        "type" : "object"
                      }
                    },
                    "required" : [
                      "properties"
                    ]
                  },
                  {
                    "properties" : {
                      "allOf" : {
                        "contains" : {
                          "properties" : {
                            "properties" : {
                              "properties" : {
                                "component" : {
                                  "required" : [
                                    "const"
                                  ],
                                  "type" : "object"
                                }
                              },
                              "required" : [
                                "component"
                              ],
                              "type" : "object"
                            }
                          },
                          "required" : [
                            "properties"
                          ]
                        },
                        "type" : "array"
                      }
                    },
                    "required" : [
                      "allOf"
                    ]
                  }
                ]
              }
            }
          ],
          "description" : "Describes a reusable leaf data type (e.g. design token, value union, or payload structure). Must not define a component schema.",
          "type" : "object"
        },
        "ValidationResult" : {
          "description" : "Dynamic validation result object returned by a validation condition function or data binding.",
          "properties" : {
            "code" : {
              "description" : "Machine-readable error code (e.g. EXPIRED_CARD, OUT_OF_RANGE).",
              "type" : "string"
            },
            "message" : {
              "description" : "Human-readable error or warning message.",
              "type" : "string"
            },
            "severity" : {
              "default" : "error",
              "description" : "Severity level of the validation result.",
              "enum" : [
                "error",
                "warning",
                "info"
              ],
              "type" : "string"
            },
            "valid" : {
              "description" : "Whether the check passed.",
              "type" : "boolean"
            }
          },
          "required" : [
            "valid"
          ],
          "type" : "object"
        }
      },
      "$id" : "https://a2ui.org/specification/v1_0/catalog_definition.json",
      "$schema" : "https://json-schema.org/draft/2020-12/schema",
      "additionalProperties" : false,
      "description" : "A collection of component and function definitions.",
      "properties" : {
        "$defs" : {
          "additionalProperties" : {
            "$ref" : "#/$defs/LeafDefinition"
          },
          "description" : "Standardized schema definitions referenced from outside the catalog file, and custom leaf definitions.",
          "properties" : {
            "anyComponent" : {
              "$ref" : "https://json-schema.org/draft/2020-12/schema",
              "description" : "Unified validation schema for all components.",
              "title" : "A2UI Any Component Schema"
            },
            "anyFunction" : {
              "$ref" : "https://json-schema.org/draft/2020-12/schema",
              "description" : "Unified validation schema for all functions.",
              "title" : "A2UI Any Function Schema"
            }
          },
          "required" : [
            "anyComponent",
            "anyFunction"
          ],
          "type" : "object"
        },
        "$id" : {
          "type" : "string"
        },
        "$schema" : {
          "type" : "string"
        },
        "catalogId" : {
          "description" : "Unique identifier for this catalog.",
          "type" : "string"
        },
        "components" : {
          "additionalProperties" : {
            "$ref" : "#/$defs/ComponentDefinition"
          },
          "description" : "Definitions for UI components supported by this catalog.",
          "propertyNames" : {
            "not" : {
              "const" : "Surface"
            }
          },
          "type" : "object"
        },
        "description" : {
          "description" : "A human-readable description of the catalog.",
          "type" : "string"
        },
        "functions" : {
          "additionalProperties" : {
            "$ref" : "#/$defs/FunctionDefinition"
          },
          "description" : "Definitions for functions supported by this catalog.",
          "type" : "object"
        },
        "instructions" : {
          "description" : "Markdown-formatted design guidelines or instructions specific to this catalog.",
          "type" : "string"
        },
        "metadata" : {
          "additionalProperties" : false,
          "description" : "Optional catalog-level metadata.",
          "properties" : {
            "extensions" : {
              "$ref" : "common_types.json#/$defs/Extensions"
            }
          },
          "type" : "object"
        },
        "protocolVersion" : {
          "default" : "0.9",
          "description" : "The A2UI specification version of this catalog definition (e.g. '1.0'). Defaults to '0.9' if omitted.",
          "pattern" : "^(0|[1-9][0-9]*)\\\\.(0|[1-9][0-9]*)(?:\\\\.(0|[1-9][0-9]*))?(?:-((?:0|[1-9][0-9]*|[0-9]*[a-zA-Z-][0-9a-zA-Z-]*)(?:\\\\.(?:0|[1-9][0-9]*|[0-9]*[a-zA-Z-][0-9a-zA-Z-]*))*))?(?:\\\\+([0-9a-zA-Z-]+(?:\\\\.[0-9a-zA-Z-]+)*))?$",
          "type" : "string"
        },
        "title" : {
          "description" : "The title of the catalog.",
          "type" : "string"
        }
      },
      "required" : [
        "catalogId"
      ],
      "title" : "A2UI Catalog Definition Schema",
      "type" : "object"
    }
    """
}

/// A2UI v1.0 agent-to-renderer message JSON Schema.
public enum V10AgentToRendererSchema {
  public static let schemaURI = "https://a2ui.org/specification/v1_0/agent_to_renderer.json"

  public static let document: JSONValue = parseEmbedded(rawDocument)

  private static func parseEmbedded(_ raw: String) -> JSONValue {
    do {
      return try JSONValue.parse(raw)
    } catch {
      assertionFailure("Failed to parse embedded V10AgentToRendererSchema document: \(error)")
      return .object([:])
    }
  }

  private static let rawDocument = """
    {
      "$defs" : {
        "AgentFunctionResponseMessage" : {
          "additionalProperties" : false,
          "properties" : {
            "agentFunctionResponse" : {
              "$ref" : "common_types.json#/$defs/FunctionResponse"
            },
            "version" : {
              "const" : "1.0"
            }
          },
          "required" : [
            "agentFunctionResponse",
            "version"
          ],
          "type" : "object"
        },
        "CallRendererFunctionMessage" : {
          "additionalProperties" : false,
          "properties" : {
            "callRendererFunction" : {
              "additionalProperties" : false,
              "description" : "Signals the renderer to execute a function locally on behalf of the agent.",
              "properties" : {
                "callFunction" : {
                  "allOf" : [
                    {
                      "$ref" : "common_types.json#/$defs/FunctionCall"
                    },
                    {
                      "required" : [
                        "catalogId"
                      ]
                    }
                  ]
                },
                "functionCallId" : {
                  "$ref" : "common_types.json#/$defs/CallId",
                  "description" : "Unique ID for this instance of the function call. The renderer MUST copy this ID into the return response."
                },
                "surfaceId" : {
                  "description" : "Optional ID of the surface whose data model provides the evaluation context for this call. If omitted, the function executes in a surface-independent root context with an empty data model.",
                  "type" : "string"
                }
              },
              "required" : [
                "functionCallId",
                "callFunction"
              ],
              "type" : "object"
            },
            "version" : {
              "const" : "1.0"
            }
          },
          "required" : [
            "callRendererFunction",
            "version"
          ],
          "type" : "object"
        },
        "Component" : {
          "allOf" : [
            {
              "$ref" : "common_types.json#/$defs/ComponentCommon"
            },
            {
              "$ref" : "catalog.json#/$defs/anyComponent"
            },
            {
              "properties" : {
                "component" : {
                  "not" : {
                    "const" : "Surface"
                  }
                }
              },
              "type" : "object"
            }
          ],
          "description" : "A UI component for the surface, combining baseline envelope properties with the catalog component definition.",
          "unevaluatedProperties" : false
        },
        "ComponentsList" : {
          "description" : "A list containing UI components for the surface.",
          "items" : {
            "$ref" : "#/$defs/Component"
          },
          "minItems" : 1,
          "type" : "array"
        },
        "CreateSurfaceMessage" : {
          "additionalProperties" : false,
          "properties" : {
            "createSurface" : {
              "additionalProperties" : false,
              "description" : "Signals the renderer to create a new surface and begin rendering it. Creating a surface implicitly instantiates the canonical 'Surface' container component ('common_types.json#/$defs/Surface') with 'child': 'root'. It is an error to try to create a surface with an existing ID without first deleting it; surfaceId MUST be globally unique for the renderer's lifetime. The component tree and initial data model may be provided inline via 'components' and 'dataModel', or sent later in 'updateComponents' and/or 'updateDataModel' messages for the same surfaceId.",
              "properties" : {
                "catalogId" : {
                  "description" : "A string that uniquely identifies the default catalog for this surface. It is recommended to prefix this with an internet domain that you own, to avoid conflicts e.g. 'mycompany.com:somecatalog'. Components that do not explicitly specify @catalogId and function calls that do not explicitly specify catalogId will use this surface-level default catalogId.",
                  "type" : "string"
                },
                "components" : {
                  "$ref" : "#/$defs/ComponentsList"
                },
                "dataModel" : {
                  "additionalProperties" : true,
                  "description" : "The initial root data model object for the surface.",
                  "type" : "object"
                },
                "metadata" : {
                  "additionalProperties" : false,
                  "description" : "Optional surface-level metadata.",
                  "properties" : {
                    "extensions" : {
                      "$ref" : "common_types.json#/$defs/Extensions"
                    }
                  },
                  "type" : "object"
                },
                "sendDataModel" : {
                  "description" : "If true, the renderer will send the full data model of this surface in the metadata of every A2A message sent to the agent that created the surface. Defaults to false.",
                  "type" : "boolean"
                },
                "surfaceId" : {
                  "description" : "The unique identifier for the UI surface to be rendered. It must be globally unique for the renderer's lifetime.",
                  "type" : "string"
                }
              },
              "required" : [
                "surfaceId"
              ],
              "type" : "object"
            },
            "version" : {
              "const" : "1.0"
            }
          },
          "required" : [
            "createSurface",
            "version"
          ],
          "type" : "object"
        },
        "DeleteSurfaceMessage" : {
          "additionalProperties" : false,
          "properties" : {
            "deleteSurface" : {
              "additionalProperties" : false,
              "description" : "Signals the renderer to delete the surface identified by 'surfaceId'. The createSurface message MUST have been previously sent for this surfaceId.",
              "properties" : {
                "surfaceId" : {
                  "description" : "The unique identifier for the UI surface to be deleted. It must be globally unique for the renderer's lifetime.",
                  "type" : "string"
                }
              },
              "required" : [
                "surfaceId"
              ],
              "type" : "object"
            },
            "version" : {
              "const" : "1.0"
            }
          },
          "required" : [
            "deleteSurface",
            "version"
          ],
          "type" : "object"
        },
        "UpdateComponentsMessage" : {
          "additionalProperties" : false,
          "properties" : {
            "updateComponents" : {
              "additionalProperties" : false,
              "description" : "Updates a surface with a new set of components. This message can be sent multiple times to update the component tree of an existing surface. One of the components in one of the components lists MUST have an 'id' of 'root' to serve as the root of the component tree. The createSurface message MUST have been previously sent for this surfaceId.",
              "properties" : {
                "components" : {
                  "$ref" : "#/$defs/ComponentsList"
                },
                "surfaceId" : {
                  "description" : "The unique identifier for the UI surface to be updated. It must be globally unique for the renderer's lifetime.",
                  "type" : "string"
                }
              },
              "required" : [
                "surfaceId",
                "components"
              ],
              "type" : "object"
            },
            "version" : {
              "const" : "1.0"
            }
          },
          "required" : [
            "updateComponents",
            "version"
          ],
          "type" : "object"
        },
        "UpdateDataModelMessage" : {
          "additionalProperties" : false,
          "properties" : {
            "updateDataModel" : {
              "additionalProperties" : false,
              "description" : "Updates the data model for an existing surface. This message can be sent multiple times to update the data model. The createSurface message MUST have been previously sent for this surfaceId.",
              "properties" : {
                "path" : {
                  "description" : "An optional path to a location within the data model (e.g., '/user/name'). If omitted, or set to '/', refers to the entire data model.",
                  "type" : "string"
                },
                "surfaceId" : {
                  "description" : "The unique identifier for the UI surface this data model update applies to. It must be globally unique for the renderer's lifetime.",
                  "type" : "string"
                },
                "value" : {
                  "description" : "The data to be updated in the data model. To delete the key/value at 'path', set 'value' explicitly to null."
                }
              },
              "required" : [
                "surfaceId",
                "value"
              ],
              "type" : "object"
            },
            "version" : {
              "const" : "1.0"
            }
          },
          "required" : [
            "updateDataModel",
            "version"
          ],
          "type" : "object"
        }
      },
      "$id" : "https://a2ui.org/specification/v1_0/agent_to_renderer.json",
      "$schema" : "https://json-schema.org/draft/2020-12/schema",
      "description" : "Describes a JSON payload for an A2UI message, which is used to dynamically construct and update user interfaces.",
      "oneOf" : [
        {
          "$ref" : "#/$defs/CreateSurfaceMessage"
        },
        {
          "$ref" : "#/$defs/UpdateComponentsMessage"
        },
        {
          "$ref" : "#/$defs/UpdateDataModelMessage"
        },
        {
          "$ref" : "#/$defs/DeleteSurfaceMessage"
        },
        {
          "$ref" : "#/$defs/CallRendererFunctionMessage"
        },
        {
          "$ref" : "#/$defs/AgentFunctionResponseMessage"
        }
      ],
      "title" : "A2UI Message Schema",
      "type" : "object"
    }
    """
}

/// A2UI v1.0 renderer-to-agent event JSON Schema.
public enum V10RendererToAgentSchema {
  public static let schemaURI = "https://a2ui.org/specification/v1_0/renderer_to_agent.json"

  public static let document: JSONValue = parseEmbedded(rawDocument)

  private static func parseEmbedded(_ raw: String) -> JSONValue {
    do {
      return try JSONValue.parse(raw)
    } catch {
      assertionFailure("Failed to parse embedded V10RendererToAgentSchema document: \(error)")
      return .object([:])
    }
  }

  private static let rawDocument = """
    {
      "$id" : "https://a2ui.org/specification/v1_0/renderer_to_agent.json",
      "$schema" : "https://json-schema.org/draft/2020-12/schema",
      "description" : "Describes a JSON payload for a renderer-to-agent event message.",
      "maxProperties" : 2,
      "minProperties" : 2,
      "oneOf" : [
        {
          "required" : [
            "action",
            "version"
          ]
        },
        {
          "required" : [
            "callAgentFunction",
            "version"
          ]
        },
        {
          "required" : [
            "rendererFunctionResponse",
            "version"
          ]
        },
        {
          "required" : [
            "error",
            "version"
          ]
        }
      ],
      "properties" : {
        "action" : {
          "description" : "Reports a user-initiated action from a component.",
          "properties" : {
            "context" : {
              "additionalProperties" : true,
              "description" : "A JSON object containing the key-value pairs from the component's action.event.context, after resolving all data bindings.",
              "type" : "object"
            },
            "metadata" : {
              "additionalProperties" : false,
              "description" : "Optional renderer-side metadata to send back to the agent with the action.",
              "properties" : {
                "extensions" : {
                  "$ref" : "common_types.json#/$defs/Extensions"
                }
              },
              "type" : "object"
            },
            "name" : {
              "description" : "The name of the action, taken from the component's action.event.name property.",
              "type" : "string"
            },
            "sourceComponentId" : {
              "description" : "The id of the component that triggered the event.",
              "type" : "string"
            },
            "surfaceId" : {
              "description" : "The id of the surface where the event originated. It must be globally unique for the renderer's lifetime.",
              "type" : "string"
            },
            "timestamp" : {
              "description" : "An ISO 8601 timestamp of when the event occurred.",
              "format" : "date-time",
              "type" : "string"
            },
            "userMessage" : {
              "description" : "An optional human-readable string describing the action performed by the user, taken from the component's action.event.userMessage property after resolving bindings.",
              "type" : "string"
            }
          },
          "required" : [
            "name",
            "surfaceId",
            "sourceComponentId",
            "timestamp",
            "context"
          ],
          "type" : "object"
        },
        "callAgentFunction" : {
          "additionalProperties" : false,
          "description" : "Signals the agent to execute a function remotely on behalf of the renderer.",
          "properties" : {
            "callFunction" : {
              "$ref" : "common_types.json#/$defs/FunctionCall"
            },
            "functionCallId" : {
              "$ref" : "common_types.json#/$defs/CallId",
              "description" : "Unique ID for this instance of the function call. The agent MUST copy this ID into the return response."
            },
            "surfaceId" : {
              "description" : "The surface ID where the call originated.",
              "type" : "string"
            }
          },
          "required" : [
            "surfaceId",
            "functionCallId",
            "callFunction"
          ],
          "type" : "object"
        },
        "error" : {
          "description" : "Reports a renderer-side error.",
          "oneOf" : [
            {
              "additionalProperties" : false,
              "properties" : {
                "code" : {
                  "enum" : [
                    "VALIDATION_FAILED",
                    "UNALLOWED_PARENT",
                    "UNALLOWED_CHILD"
                  ]
                },
                "message" : {
                  "description" : "A short one or two sentence description of why validation failed.",
                  "type" : "string"
                },
                "path" : {
                  "description" : "The JSON pointer to the field that failed validation (e.g. '/components/0/text').",
                  "type" : "string"
                },
                "surfaceId" : {
                  "description" : "The id of the surface where the error occurred. It must be globally unique for the renderer's lifetime.",
                  "type" : "string"
                }
              },
              "required" : [
                "code",
                "path",
                "message",
                "surfaceId"
              ],
              "title" : "Validation Failed Error",
              "type" : "object"
            },
            {
              "additionalProperties" : true,
              "oneOf" : [
                {
                  "not" : {
                    "required" : [
                      "functionCallId"
                    ]
                  },
                  "required" : [
                    "surfaceId"
                  ]
                },
                {
                  "not" : {
                    "required" : [
                      "surfaceId"
                    ]
                  },
                  "required" : [
                    "functionCallId"
                  ]
                }
              ],
              "properties" : {
                "code" : {
                  "not" : {
                    "enum" : [
                      "VALIDATION_FAILED",
                      "UNALLOWED_PARENT",
                      "UNALLOWED_CHILD"
                    ]
                  },
                  "type" : "string"
                },
                "functionCallId" : {
                  "$ref" : "common_types.json#/$defs/CallId",
                  "description" : "The unique ID of the function invocation, which must be identical to the value specified in the function invocation."
                },
                "message" : {
                  "description" : "A short one or two sentence description of why the error occurred.",
                  "type" : "string"
                },
                "surfaceId" : {
                  "description" : "The id of the surface where the error occurred. It must be globally unique for the renderer's lifetime.",
                  "type" : "string"
                }
              },
              "required" : [
                "code",
                "message"
              ],
              "title" : "Generic Error",
              "type" : "object"
            }
          ]
        },
        "rendererFunctionResponse" : {
          "$ref" : "common_types.json#/$defs/FunctionResponse"
        },
        "version" : {
          "const" : "1.0"
        }
      },
      "title" : "A2UI Renderer-to-Agent Event Schema",
      "type" : "object"
    }
    """
}

/// A2UI v1.0 renderer capabilities JSON Schema.
public enum V10RendererCapabilitiesSchema {
  public static let schemaURI = "https://a2ui.org/specification/v1_0/renderer_capabilities.json"

  public static let document: JSONValue = parseEmbedded(rawDocument)

  private static func parseEmbedded(_ raw: String) -> JSONValue {
    do {
      return try JSONValue.parse(raw)
    } catch {
      assertionFailure("Failed to parse embedded V10RendererCapabilitiesSchema document: \(error)")
      return .object([:])
    }
  }

  private static let rawDocument = """
    {
      "$id" : "https://a2ui.org/specification/v1_0/renderer_capabilities.json",
      "$schema" : "https://json-schema.org/draft/2020-12/schema",
      "description" : "A schema for the a2uiRendererCapabilities object, which is sent from the renderer to the agent as part of the A2A metadata to describe the renderer's UI rendering capabilities.",
      "properties" : {
        "1.0" : {
          "description" : "The capabilities structure for version 1.0 of the A2UI protocol.",
          "properties" : {
            "inlineCatalogs" : {
              "description" : "An array of inline catalog definitions, which can contain both components and functions. This should only be provided if the agent declares 'acceptsInlineCatalogs: true' in its capabilities.",
              "items" : {
                "$ref" : "https://a2ui.org/specification/v1_0/catalog_definition.json"
              },
              "type" : "array"
            },
            "supportedCatalogIds" : {
              "description" : "An array of string identifiers for each of the component and function catalogs supported by the renderer. Multiple catalogs can be mixed in a single surface.",
              "items" : {
                "type" : "string"
              },
              "type" : "array"
            }
          },
          "required" : [
            "supportedCatalogIds"
          ],
          "type" : "object"
        }
      },
      "required" : [
        "1.0"
      ],
      "title" : "A2UI Renderer Capabilities Schema",
      "type" : "object"
    }
    """
}

/// Namespace for A2UI common type schema URIs and schema registration.
public enum A2UICommonSchema {
  public static let baseURI = V09CommonTypesSchema.baseURI

  public static func uri(for name: String) -> String {
    V09CommonTypesSchema.uri(for: name)
  }

  public static let v10BaseURI = V10CommonTypesSchema.baseURI

  public static let v10CatalogDefinitionURI = V10CatalogDefinitionSchema.schemaURI

  public static func v10URI(for name: String) -> String {
    V10CommonTypesSchema.uri(for: name)
  }

  public static let document: JSONValue = V09CommonTypesSchema.document

  public static let v10Document: JSONValue = V10CommonTypesSchema.document

  public static let v10CatalogDefinitionDocument: JSONValue =
    V10CatalogDefinitionSchema.document

  public static let v09CatalogFunctionStubDocument: JSONValue =
    V09CommonTypesSchema.catalogFunctionStubDocument

  public static let v10CatalogFunctionStubDocument: JSONValue =
    V10CommonTypesSchema.catalogFunctionStubDocument

  /// The shared schema documents by every URL a `$ref` may name them with, for
  /// `remoteSchema` storage. A document under an alias URL is a copy whose `$id` is that
  /// alias, so swift-json-schema builds it once per context rather than once per `$ref`.
  public static let allSchemas: [String: JSONValue] = RemoteSchemaAliases.identifyingAliases(
    in: [
      baseURI: document,
      v10BaseURI: v10Document,
      "common_types.json": v10Document,
      "https://swift-json-schema.invalid/common_types.json": v10Document,
      "https://a2ui.org/specification/v1_0/catalogs/basic/common_types.json": v10Document,
      v10CatalogDefinitionURI: v10CatalogDefinitionDocument,
      "catalog_definition.json": v10CatalogDefinitionDocument,
      "https://swift-json-schema.invalid/catalog_definition.json":
        v10CatalogDefinitionDocument,
      "https://a2ui.org/schemas/v0_9_1/catalog.json": v09CatalogFunctionStubDocument,
      "https://a2ui.org/specification/v0_9/catalog.json": v09CatalogFunctionStubDocument,
      "https://a2ui.org/specification/v0_9_1/catalog.json": v09CatalogFunctionStubDocument,
      "https://a2ui.org/specification/v1_0/catalog.json": v10CatalogFunctionStubDocument,
      "catalog.json": v10CatalogFunctionStubDocument,
      "https://swift-json-schema.invalid/catalog.json": v10CatalogFunctionStubDocument,
    ]
  )
}
