// AUTO-GENERATED FILE - DO NOT EDIT MANUALLY
import A2UICore
import A2UIJSON
import JSONSchema

extension V09BasicCatalogComponents {
  // MARK: - AudioPlayer (v0.9)
  public static let audioPlayer = AnyComponentAPI(
    name: "AudioPlayer",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "component" : {
                  "const" : "AudioPlayer"
                },
                "description" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString",
                  "description" : "A description of the audio, such as a title or summary."
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "url" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString",
                  "description" : "The URL of the audio to be played."
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "url"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - AudioPlayer (v1.0)
  public static let audioPlayer = AnyComponentAPI(
    name: "AudioPlayer",
    schema: try! Schema(
      instance: """
        {
          "properties" : {
            "@accessibility" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
            },
            "@catalogId" : {
              "type" : "string"
            },
            "@metadata" : {
              "additionalProperties" : false,
              "properties" : {
                "extensions" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                }
              },
              "type" : "object"
            },
            "component" : {
              "const" : "AudioPlayer"
            },
            "description" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
              "description" : "A description of the audio, such as a title or summary."
            },
            "id" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
            },
            "url" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
              "description" : "The URL of the audio to be played."
            },
            "weight" : {
              "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
              "type" : "number"
            }
          },
          "required" : [
            "component",
            "url"
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - Button (v0.9)
  public static let button = AnyComponentAPI(
    name: "Button",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/Checkable"
            },
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "action" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/Action"
                },
                "child" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId",
                  "description" : "The ID of the child component. Use a 'Text' component for a labeled button. Only use an 'Icon' if the requirements explicitly ask for an icon-only button."
                },
                "component" : {
                  "const" : "Button"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "variant" : {
                  "default" : "default",
                  "description" : "A hint for the button style. If omitted, a default button style is used. 'primary' indicates this is the main call-to-action button. 'borderless' means the button has no visual border or background, making its child content appear like a clickable link.",
                  "enum" : [
                    "default",
                    "primary",
                    "borderless"
                  ],
                  "type" : "string"
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "child",
                "action"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - Button (v1.0)
  public static let button = AnyComponentAPI(
    name: "Button",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Checkable"
            },
            {
              "properties" : {
                "@accessibility" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
                },
                "@catalogId" : {
                  "type" : "string"
                },
                "@metadata" : {
                  "additionalProperties" : false,
                  "properties" : {
                    "extensions" : {
                      "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                    }
                  },
                  "type" : "object"
                },
                "action" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Action"
                },
                "child" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Child",
                  "description" : "The ID of the child component. Use a 'Text' component for a labeled button. Only use an 'Icon' if the requirements explicitly ask for an icon-only button."
                },
                "component" : {
                  "const" : "Button"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
                },
                "variant" : {
                  "default" : "default",
                  "description" : "A hint for the button style. If omitted, a default button style is used. 'primary' indicates this is the main call-to-action button. 'borderless' means the button has no visual border or background, making its child content appear like a clickable link.",
                  "enum" : [
                    "default",
                    "primary",
                    "borderless"
                  ],
                  "type" : "string"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "child",
                "action"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - Card (v0.9)
  public static let card = AnyComponentAPI(
    name: "Card",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "child" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId",
                  "description" : "The ID of the single child component to be rendered inside the card. To display multiple elements, you MUST wrap them in a layout component (like Column or Row) and pass that container's ID here. Do NOT pass multiple IDs or a non-existent ID."
                },
                "component" : {
                  "const" : "Card"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "child"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - Card (v1.0)
  public static let card = AnyComponentAPI(
    name: "Card",
    schema: try! Schema(
      instance: """
        {
          "properties" : {
            "@accessibility" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
            },
            "@catalogId" : {
              "type" : "string"
            },
            "@metadata" : {
              "additionalProperties" : false,
              "properties" : {
                "extensions" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                }
              },
              "type" : "object"
            },
            "child" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Child",
              "description" : "The ID of the single child component to be rendered inside the card. To display multiple elements, you MUST wrap them in a layout component (like Column or Row) and pass that container's ID here. Do NOT pass multiple IDs or a non-existent ID."
            },
            "component" : {
              "const" : "Card"
            },
            "id" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
            },
            "weight" : {
              "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
              "type" : "number"
            }
          },
          "required" : [
            "component",
            "child"
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - CheckBox (v0.9)
  public static let checkBox = AnyComponentAPI(
    name: "CheckBox",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/Checkable"
            },
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "component" : {
                  "const" : "CheckBox"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "label" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString",
                  "description" : "The text to display next to the checkbox."
                },
                "value" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicBoolean",
                  "description" : "The current state of the checkbox (true for checked, false for unchecked)."
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "label",
                "value"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - CheckBox (v1.0)
  public static let checkBox = AnyComponentAPI(
    name: "CheckBox",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Checkable"
            },
            {
              "properties" : {
                "@accessibility" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
                },
                "@catalogId" : {
                  "type" : "string"
                },
                "@metadata" : {
                  "additionalProperties" : false,
                  "properties" : {
                    "extensions" : {
                      "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                    }
                  },
                  "type" : "object"
                },
                "component" : {
                  "const" : "CheckBox"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
                },
                "label" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
                  "description" : "The text to display next to the checkbox."
                },
                "value" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicBoolean",
                  "description" : "The current state of the checkbox (true for checked, false for unchecked)."
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "label",
                "value"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - ChoicePicker (v0.9)
  public static let choicePicker = AnyComponentAPI(
    name: "ChoicePicker",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/Checkable"
            },
            {
              "description" : "A component that allows selecting one or more options from a list.",
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "component" : {
                  "const" : "ChoicePicker"
                },
                "displayStyle" : {
                  "default" : "checkbox",
                  "description" : "The display style of the component.",
                  "enum" : [
                    "checkbox",
                    "chips"
                  ],
                  "type" : "string"
                },
                "filterable" : {
                  "default" : false,
                  "description" : "If true, displays a search input to filter the options.",
                  "type" : "boolean"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "label" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString",
                  "description" : "The label for the group of options."
                },
                "options" : {
                  "description" : "The list of available options to choose from.",
                  "items" : {
                    "additionalProperties" : false,
                    "properties" : {
                      "label" : {
                        "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString",
                        "description" : "The text to display for this option."
                      },
                      "value" : {
                        "description" : "The stable value associated with this option.",
                        "type" : "string"
                      }
                    },
                    "required" : [
                      "label",
                      "value"
                    ],
                    "type" : "object"
                  },
                  "type" : "array"
                },
                "value" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicStringList",
                  "description" : "The list of currently selected values. This should be bound to a string array in the data model."
                },
                "variant" : {
                  "default" : "mutuallyExclusive",
                  "description" : "A hint for how the choice picker should be displayed and behave.",
                  "enum" : [
                    "multipleSelection",
                    "mutuallyExclusive"
                  ],
                  "type" : "string"
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "options",
                "value"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - ChoicePicker (v1.0)
  public static let choicePicker = AnyComponentAPI(
    name: "ChoicePicker",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Checkable"
            },
            {
              "properties" : {
                "@accessibility" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
                },
                "@catalogId" : {
                  "type" : "string"
                },
                "@metadata" : {
                  "additionalProperties" : false,
                  "properties" : {
                    "extensions" : {
                      "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                    }
                  },
                  "type" : "object"
                },
                "component" : {
                  "const" : "ChoicePicker"
                },
                "displayStyle" : {
                  "default" : "checkbox",
                  "description" : "The display style of the component.",
                  "enum" : [
                    "checkbox",
                    "chips"
                  ],
                  "type" : "string"
                },
                "filterable" : {
                  "default" : false,
                  "description" : "If true, displays a search input to filter the options.",
                  "type" : "boolean"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
                },
                "label" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
                  "description" : "The label for the group of options."
                },
                "options" : {
                  "description" : "The list of available options to choose from.",
                  "items" : {
                    "additionalProperties" : false,
                    "properties" : {
                      "label" : {
                        "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
                        "description" : "The text to display for this option."
                      },
                      "value" : {
                        "description" : "The stable value associated with this option.",
                        "type" : "string"
                      }
                    },
                    "required" : [
                      "label",
                      "value"
                    ],
                    "type" : "object"
                  },
                  "type" : "array"
                },
                "value" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicStringList",
                  "description" : "The list of currently selected values. This should be bound to a string array in the data model."
                },
                "variant" : {
                  "default" : "mutuallyExclusive",
                  "description" : "A hint for how the choice picker should be displayed and behave.",
                  "enum" : [
                    "multipleSelection",
                    "mutuallyExclusive"
                  ],
                  "type" : "string"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "options",
                "value"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - Column (v0.9)
  public static let column = AnyComponentAPI(
    name: "Column",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "description" : "A layout component that arranges its children vertically. To create a grid layout, nest Rows within this Column.",
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "align" : {
                  "default" : "stretch",
                  "description" : "Defines the alignment of children along the cross axis (horizontally). This is similar to the CSS 'align-items' property.",
                  "enum" : [
                    "center",
                    "end",
                    "start",
                    "stretch"
                  ],
                  "type" : "string"
                },
                "children" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ChildList",
                  "description" : "Defines the children. Use an array of strings for a fixed set of children, or a template object to generate children from a data list. Children cannot be defined inline, they must be referred to by ID."
                },
                "component" : {
                  "const" : "Column"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "justify" : {
                  "default" : "start",
                  "description" : "Defines the arrangement of children along the main axis (vertically). Use 'spaceBetween' to push items to the edges (e.g. header at top, footer at bottom), or 'start'/'end'/'center' to pack them together.",
                  "enum" : [
                    "start",
                    "center",
                    "end",
                    "spaceBetween",
                    "spaceAround",
                    "spaceEvenly",
                    "stretch"
                  ],
                  "type" : "string"
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "children"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - Column (v1.0)
  public static let column = AnyComponentAPI(
    name: "Column",
    schema: try! Schema(
      instance: """
        {
          "properties" : {
            "@accessibility" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
            },
            "@catalogId" : {
              "type" : "string"
            },
            "@metadata" : {
              "additionalProperties" : false,
              "properties" : {
                "extensions" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                }
              },
              "type" : "object"
            },
            "align" : {
              "default" : "stretch",
              "description" : "Defines the alignment of children along the cross axis (horizontally). This is similar to the CSS 'align-items' property.",
              "enum" : [
                "center",
                "end",
                "start",
                "stretch"
              ],
              "type" : "string"
            },
            "children" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ChildList",
              "description" : "Defines the children. Use an array of strings for a fixed set of children, or a template object to generate children from a data list. Children cannot be defined inline, they must be referred to by ID."
            },
            "component" : {
              "const" : "Column"
            },
            "id" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
            },
            "justify" : {
              "default" : "start",
              "description" : "Defines the arrangement of children along the main axis (vertically). Use 'spaceBetween' to push items to the edges (e.g. header at top, footer at bottom), or 'start'/'end'/'center' to pack them together.",
              "enum" : [
                "start",
                "center",
                "end",
                "spaceBetween",
                "spaceAround",
                "spaceEvenly",
                "stretch"
              ],
              "type" : "string"
            },
            "weight" : {
              "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
              "type" : "number"
            }
          },
          "required" : [
            "component",
            "children"
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - DateTimeInput (v0.9)
  public static let dateTimeInput = AnyComponentAPI(
    name: "DateTimeInput",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/Checkable"
            },
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "component" : {
                  "const" : "DateTimeInput"
                },
                "enableDate" : {
                  "default" : false,
                  "description" : "If true, allows the user to select a date.",
                  "type" : "boolean"
                },
                "enableTime" : {
                  "default" : false,
                  "description" : "If true, allows the user to select a time.",
                  "type" : "boolean"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "label" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString",
                  "description" : "The text label for the input field."
                },
                "max" : {
                  "allOf" : [
                    {
                      "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString"
                    },
                    {
                      "if" : {
                        "type" : "string"
                      },
                      "then" : {
                        "oneOf" : [
                          {
                            "format" : "date"
                          },
                          {
                            "format" : "time"
                          },
                          {
                            "format" : "date-time"
                          }
                        ]
                      }
                    }
                  ],
                  "description" : "The maximum allowed date/time in ISO 8601 format."
                },
                "min" : {
                  "allOf" : [
                    {
                      "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString"
                    },
                    {
                      "if" : {
                        "type" : "string"
                      },
                      "then" : {
                        "oneOf" : [
                          {
                            "format" : "date"
                          },
                          {
                            "format" : "time"
                          },
                          {
                            "format" : "date-time"
                          }
                        ]
                      }
                    }
                  ],
                  "description" : "The minimum allowed date/time in ISO 8601 format."
                },
                "value" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString",
                  "description" : "The selected date and/or time value in ISO 8601 format. If not yet set, initialize with an empty string."
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "value"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas,
      formatValidators: DefaultFormatValidators.all
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - DateTimeInput (v1.0)
  public static let dateTimeInput = AnyComponentAPI(
    name: "DateTimeInput",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Checkable"
            },
            {
              "properties" : {
                "@accessibility" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
                },
                "@catalogId" : {
                  "type" : "string"
                },
                "@metadata" : {
                  "additionalProperties" : false,
                  "properties" : {
                    "extensions" : {
                      "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                    }
                  },
                  "type" : "object"
                },
                "component" : {
                  "const" : "DateTimeInput"
                },
                "enableDate" : {
                  "default" : false,
                  "description" : "If true, allows the user to select a date.",
                  "type" : "boolean"
                },
                "enableTime" : {
                  "default" : false,
                  "description" : "If true, allows the user to select a time.",
                  "type" : "boolean"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
                },
                "label" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
                  "description" : "The text label for the input field."
                },
                "max" : {
                  "allOf" : [
                    {
                      "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString"
                    },
                    {
                      "if" : {
                        "type" : "string"
                      },
                      "then" : {
                        "oneOf" : [
                          {
                            "format" : "date"
                          },
                          {
                            "format" : "time"
                          },
                          {
                            "format" : "date-time"
                          }
                        ]
                      }
                    }
                  ],
                  "description" : "The maximum allowed date/time in ISO 8601 format."
                },
                "min" : {
                  "allOf" : [
                    {
                      "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString"
                    },
                    {
                      "if" : {
                        "type" : "string"
                      },
                      "then" : {
                        "oneOf" : [
                          {
                            "format" : "date"
                          },
                          {
                            "format" : "time"
                          },
                          {
                            "format" : "date-time"
                          }
                        ]
                      }
                    }
                  ],
                  "description" : "The minimum allowed date/time in ISO 8601 format."
                },
                "value" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
                  "description" : "The selected date and/or time value in ISO 8601 format. If not yet set, initialize with an empty string."
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "value"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas,
      formatValidators: DefaultFormatValidators.all
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - Divider (v0.9)
  public static let divider = AnyComponentAPI(
    name: "Divider",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "axis" : {
                  "default" : "horizontal",
                  "description" : "The orientation of the divider.",
                  "enum" : [
                    "horizontal",
                    "vertical"
                  ],
                  "type" : "string"
                },
                "component" : {
                  "const" : "Divider"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - Divider (v1.0)
  public static let divider = AnyComponentAPI(
    name: "Divider",
    schema: try! Schema(
      instance: """
        {
          "properties" : {
            "@accessibility" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
            },
            "@catalogId" : {
              "type" : "string"
            },
            "@metadata" : {
              "additionalProperties" : false,
              "properties" : {
                "extensions" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                }
              },
              "type" : "object"
            },
            "axis" : {
              "default" : "horizontal",
              "description" : "The orientation of the divider.",
              "enum" : [
                "horizontal",
                "vertical"
              ],
              "type" : "string"
            },
            "component" : {
              "const" : "Divider"
            },
            "id" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
            },
            "weight" : {
              "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
              "type" : "number"
            }
          },
          "required" : [
            "component"
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - Icon (v0.9)
  public static let icon = AnyComponentAPI(
    name: "Icon",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "component" : {
                  "const" : "Icon"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "name" : {
                  "description" : "The name of the icon to display.",
                  "oneOf" : [
                    {
                      "enum" : [
                        "accountCircle",
                        "add",
                        "arrowBack",
                        "arrowForward",
                        "attachFile",
                        "calendarToday",
                        "call",
                        "camera",
                        "check",
                        "close",
                        "delete",
                        "download",
                        "edit",
                        "event",
                        "error",
                        "fastForward",
                        "favorite",
                        "favoriteOff",
                        "folder",
                        "help",
                        "home",
                        "info",
                        "locationOn",
                        "lock",
                        "lockOpen",
                        "mail",
                        "menu",
                        "moreVert",
                        "moreHoriz",
                        "notificationsOff",
                        "notifications",
                        "pause",
                        "payment",
                        "person",
                        "phone",
                        "photo",
                        "play",
                        "print",
                        "refresh",
                        "rewind",
                        "search",
                        "send",
                        "settings",
                        "share",
                        "shoppingCart",
                        "skipNext",
                        "skipPrevious",
                        "star",
                        "starHalf",
                        "starOff",
                        "stop",
                        "upload",
                        "visibility",
                        "visibilityOff",
                        "volumeDown",
                        "volumeMute",
                        "volumeOff",
                        "volumeUp",
                        "warning"
                      ],
                      "type" : "string"
                    },
                    {
                      "additionalProperties" : false,
                      "properties" : {
                        "svgPath" : {
                          "type" : "string"
                        }
                      },
                      "required" : [
                        "svgPath"
                      ],
                      "type" : "object"
                    },
                    {
                      "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DataBinding"
                    }
                  ]
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "name"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - Icon (v1.0)
  public static let icon = AnyComponentAPI(
    name: "Icon",
    schema: try! Schema(
      instance: """
        {
          "properties" : {
            "@accessibility" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
            },
            "@catalogId" : {
              "type" : "string"
            },
            "@metadata" : {
              "additionalProperties" : false,
              "properties" : {
                "extensions" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                }
              },
              "type" : "object"
            },
            "component" : {
              "const" : "Icon"
            },
            "id" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
            },
            "name" : {
              "description" : "The name of the icon to display.",
              "oneOf" : [
                {
                  "enum" : [
                    "accountCircle",
                    "add",
                    "arrowBack",
                    "arrowForward",
                    "attachFile",
                    "calendarToday",
                    "call",
                    "camera",
                    "check",
                    "close",
                    "delete",
                    "download",
                    "edit",
                    "event",
                    "error",
                    "fastForward",
                    "favorite",
                    "favoriteOff",
                    "folder",
                    "help",
                    "home",
                    "info",
                    "locationOn",
                    "lock",
                    "lockOpen",
                    "mail",
                    "menu",
                    "moreVert",
                    "moreHoriz",
                    "notificationsOff",
                    "notifications",
                    "pause",
                    "payment",
                    "person",
                    "phone",
                    "photo",
                    "play",
                    "print",
                    "refresh",
                    "rewind",
                    "search",
                    "send",
                    "settings",
                    "share",
                    "shoppingCart",
                    "skipNext",
                    "skipPrevious",
                    "star",
                    "starHalf",
                    "starOff",
                    "stop",
                    "upload",
                    "visibility",
                    "visibilityOff",
                    "volumeDown",
                    "volumeMute",
                    "volumeOff",
                    "volumeUp",
                    "warning"
                  ],
                  "type" : "string"
                },
                {
                  "additionalProperties" : false,
                  "properties" : {
                    "svgPath" : {
                      "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString"
                    }
                  },
                  "required" : [
                    "svgPath"
                  ],
                  "type" : "object"
                },
                {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DataBinding"
                }
              ]
            },
            "weight" : {
              "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
              "type" : "number"
            }
          },
          "required" : [
            "component",
            "name"
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - Image (v0.9)
  public static let image = AnyComponentAPI(
    name: "Image",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "component" : {
                  "const" : "Image"
                },
                "description" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString",
                  "description" : "Accessibility text for the image."
                },
                "fit" : {
                  "default" : "fill",
                  "description" : "Specifies how the image should be resized to fit its container. This corresponds to the CSS 'object-fit' property.",
                  "enum" : [
                    "contain",
                    "cover",
                    "fill",
                    "none",
                    "scaleDown"
                  ],
                  "type" : "string"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "url" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString",
                  "description" : "The URL of the image to display."
                },
                "variant" : {
                  "default" : "mediumFeature",
                  "description" : "A hint for the image size and style.",
                  "enum" : [
                    "icon",
                    "avatar",
                    "smallFeature",
                    "mediumFeature",
                    "largeFeature",
                    "header"
                  ],
                  "type" : "string"
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "url"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - Image (v1.0)
  public static let image = AnyComponentAPI(
    name: "Image",
    schema: try! Schema(
      instance: """
        {
          "properties" : {
            "@accessibility" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
            },
            "@catalogId" : {
              "type" : "string"
            },
            "@metadata" : {
              "additionalProperties" : false,
              "properties" : {
                "extensions" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                }
              },
              "type" : "object"
            },
            "component" : {
              "const" : "Image"
            },
            "description" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
              "description" : "Accessibility text for the image."
            },
            "fit" : {
              "default" : "fill",
              "description" : "Specifies how the image should be resized to fit its container. This corresponds to the CSS 'object-fit' property.",
              "enum" : [
                "contain",
                "cover",
                "fill",
                "none",
                "scaleDown"
              ],
              "type" : "string"
            },
            "id" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
            },
            "url" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
              "description" : "The URL of the image to display."
            },
            "variant" : {
              "default" : "mediumFeature",
              "description" : "A hint for the image size and style.",
              "enum" : [
                "icon",
                "avatar",
                "smallFeature",
                "mediumFeature",
                "largeFeature",
                "header"
              ],
              "type" : "string"
            },
            "weight" : {
              "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
              "type" : "number"
            }
          },
          "required" : [
            "component",
            "url"
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - List (v0.9)
  public static let list = AnyComponentAPI(
    name: "List",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "align" : {
                  "default" : "stretch",
                  "description" : "Defines the alignment of children along the cross axis.",
                  "enum" : [
                    "start",
                    "center",
                    "end",
                    "stretch"
                  ],
                  "type" : "string"
                },
                "children" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ChildList",
                  "description" : "Defines the children. Use an array of strings for a fixed set of children, or a template object to generate children from a data list."
                },
                "component" : {
                  "const" : "List"
                },
                "direction" : {
                  "default" : "vertical",
                  "description" : "The direction in which the list items are laid out.",
                  "enum" : [
                    "vertical",
                    "horizontal"
                  ],
                  "type" : "string"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "children"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - List (v1.0)
  public static let list = AnyComponentAPI(
    name: "List",
    schema: try! Schema(
      instance: """
        {
          "properties" : {
            "@accessibility" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
            },
            "@catalogId" : {
              "type" : "string"
            },
            "@metadata" : {
              "additionalProperties" : false,
              "properties" : {
                "extensions" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                }
              },
              "type" : "object"
            },
            "align" : {
              "default" : "stretch",
              "description" : "Defines the alignment of children along the cross axis.",
              "enum" : [
                "start",
                "center",
                "end",
                "stretch"
              ],
              "type" : "string"
            },
            "children" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ChildList",
              "description" : "Defines the children. Use an array of strings for a fixed set of children, or a template object to generate children from a data list."
            },
            "component" : {
              "const" : "List"
            },
            "direction" : {
              "default" : "vertical",
              "description" : "The direction in which the list items are laid out.",
              "enum" : [
                "vertical",
                "horizontal"
              ],
              "type" : "string"
            },
            "id" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
            },
            "weight" : {
              "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
              "type" : "number"
            }
          },
          "required" : [
            "component",
            "children"
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - Modal (v0.9)
  public static let modal = AnyComponentAPI(
    name: "Modal",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "component" : {
                  "const" : "Modal"
                },
                "content" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId",
                  "description" : "The ID of the component to be displayed inside the modal."
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "trigger" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId",
                  "description" : "The ID of the component that opens the modal when interacted with (e.g., a button)."
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "trigger",
                "content"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - Modal (v1.0)
  public static let modal = AnyComponentAPI(
    name: "Modal",
    schema: try! Schema(
      instance: """
        {
          "properties" : {
            "@accessibility" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
            },
            "@catalogId" : {
              "type" : "string"
            },
            "@metadata" : {
              "additionalProperties" : false,
              "properties" : {
                "extensions" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                }
              },
              "type" : "object"
            },
            "component" : {
              "const" : "Modal"
            },
            "content" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Child",
              "description" : "The ID of the component to be displayed inside the modal."
            },
            "id" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
            },
            "trigger" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Child",
              "description" : "The ID of the component that opens the modal when interacted with (e.g., a button)."
            },
            "weight" : {
              "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
              "type" : "number"
            }
          },
          "required" : [
            "component",
            "trigger",
            "content"
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - Row (v0.9)
  public static let row = AnyComponentAPI(
    name: "Row",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "description" : "A layout component that arranges its children horizontally. To create a grid layout, nest Columns within this Row.",
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "align" : {
                  "default" : "stretch",
                  "description" : "Defines the alignment of children along the cross axis (vertically). This is similar to the CSS 'align-items' property, but uses camelCase values (e.g., 'start').",
                  "enum" : [
                    "start",
                    "center",
                    "end",
                    "stretch"
                  ],
                  "type" : "string"
                },
                "children" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ChildList",
                  "description" : "Defines the children. Use an array of strings for a fixed set of children, or a template object to generate children from a data list. Children cannot be defined inline, they must be referred to by ID."
                },
                "component" : {
                  "const" : "Row"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "justify" : {
                  "default" : "start",
                  "description" : "Defines the arrangement of children along the main axis (horizontally). Use 'spaceBetween' to push items to the edges, or 'start'/'end'/'center' to pack them together.",
                  "enum" : [
                    "center",
                    "end",
                    "spaceAround",
                    "spaceBetween",
                    "spaceEvenly",
                    "start",
                    "stretch"
                  ],
                  "type" : "string"
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "children"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - Row (v1.0)
  public static let row = AnyComponentAPI(
    name: "Row",
    schema: try! Schema(
      instance: """
        {
          "properties" : {
            "@accessibility" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
            },
            "@catalogId" : {
              "type" : "string"
            },
            "@metadata" : {
              "additionalProperties" : false,
              "properties" : {
                "extensions" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                }
              },
              "type" : "object"
            },
            "align" : {
              "default" : "stretch",
              "description" : "Defines the alignment of children along the cross axis (vertically). This is similar to the CSS 'align-items' property, but uses camelCase values (e.g., 'start').",
              "enum" : [
                "start",
                "center",
                "end",
                "stretch"
              ],
              "type" : "string"
            },
            "children" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ChildList",
              "description" : "Defines the children. Use an array of strings for a fixed set of children, or a template object to generate children from a data list. Children cannot be defined inline, they must be referred to by ID."
            },
            "component" : {
              "const" : "Row"
            },
            "id" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
            },
            "justify" : {
              "default" : "start",
              "description" : "Defines the arrangement of children along the main axis (horizontally). Use 'spaceBetween' to push items to the edges, or 'start'/'end'/'center' to pack them together.",
              "enum" : [
                "center",
                "end",
                "spaceAround",
                "spaceBetween",
                "spaceEvenly",
                "start",
                "stretch"
              ],
              "type" : "string"
            },
            "weight" : {
              "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
              "type" : "number"
            }
          },
          "required" : [
            "component",
            "children"
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - Slider (v0.9)
  public static let slider = AnyComponentAPI(
    name: "Slider",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/Checkable"
            },
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "component" : {
                  "const" : "Slider"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "label" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString",
                  "description" : "The label for the slider."
                },
                "max" : {
                  "description" : "The maximum value of the slider.",
                  "type" : "number"
                },
                "min" : {
                  "default" : 0,
                  "description" : "The minimum value of the slider.",
                  "type" : "number"
                },
                "value" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicNumber",
                  "description" : "The current value of the slider."
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "value",
                "max"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - Slider (v1.0)
  public static let slider = AnyComponentAPI(
    name: "Slider",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Checkable"
            },
            {
              "properties" : {
                "@accessibility" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
                },
                "@catalogId" : {
                  "type" : "string"
                },
                "@metadata" : {
                  "additionalProperties" : false,
                  "properties" : {
                    "extensions" : {
                      "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                    }
                  },
                  "type" : "object"
                },
                "component" : {
                  "const" : "Slider"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
                },
                "label" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
                  "description" : "The label for the slider."
                },
                "max" : {
                  "description" : "The maximum value of the slider.",
                  "type" : "number"
                },
                "min" : {
                  "default" : 0,
                  "description" : "The minimum value of the slider.",
                  "type" : "number"
                },
                "steps" : {
                  "description" : "The number of discrete divisions in the slider range. If specified, the slider will snap to discrete values.",
                  "minimum" : 1,
                  "type" : "integer"
                },
                "value" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicNumber",
                  "description" : "The current value of the slider."
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "value",
                "max"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - Tabs (v0.9)
  public static let tabs = AnyComponentAPI(
    name: "Tabs",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "component" : {
                  "const" : "Tabs"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "tabs" : {
                  "description" : "An array of objects, where each object defines a tab with a title and a child component.",
                  "items" : {
                    "additionalProperties" : false,
                    "properties" : {
                      "child" : {
                        "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId",
                        "description" : "The ID of the child component."
                      },
                      "title" : {
                        "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString",
                        "description" : "The tab title."
                      }
                    },
                    "required" : [
                      "title",
                      "child"
                    ],
                    "type" : "object"
                  },
                  "minItems" : 1,
                  "type" : "array"
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "tabs"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - Tabs (v1.0)
  public static let tabs = AnyComponentAPI(
    name: "Tabs",
    schema: try! Schema(
      instance: """
        {
          "properties" : {
            "@accessibility" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
            },
            "@catalogId" : {
              "type" : "string"
            },
            "@metadata" : {
              "additionalProperties" : false,
              "properties" : {
                "extensions" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                }
              },
              "type" : "object"
            },
            "component" : {
              "const" : "Tabs"
            },
            "id" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
            },
            "tabs" : {
              "description" : "An array of objects, where each object defines a tab with a title and a child component.",
              "items" : {
                "additionalProperties" : false,
                "properties" : {
                  "child" : {
                    "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Child",
                    "description" : "The ID of the child component."
                  },
                  "title" : {
                    "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
                    "description" : "The tab title."
                  }
                },
                "required" : [
                  "title",
                  "child"
                ],
                "type" : "object"
              },
              "minItems" : 1,
              "type" : "array"
            },
            "weight" : {
              "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
              "type" : "number"
            }
          },
          "required" : [
            "component",
            "tabs"
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - Text (v0.9)
  public static let text = AnyComponentAPI(
    name: "Text",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "component" : {
                  "const" : "Text"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "text" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString",
                  "description" : "The text content to display. While simple Markdown formatting is supported (i.e. without HTML, images, or links), utilizing dedicated UI components is generally preferred for a richer and more structured presentation."
                },
                "variant" : {
                  "default" : "body",
                  "description" : "A hint for the base text style.",
                  "enum" : [
                    "h1",
                    "h2",
                    "h3",
                    "h4",
                    "h5",
                    "caption",
                    "body"
                  ],
                  "type" : "string"
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "text"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - Text (v1.0)
  public static let text = AnyComponentAPI(
    name: "Text",
    schema: try! Schema(
      instance: """
        {
          "properties" : {
            "@accessibility" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
            },
            "@catalogId" : {
              "type" : "string"
            },
            "@metadata" : {
              "additionalProperties" : false,
              "properties" : {
                "extensions" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                }
              },
              "type" : "object"
            },
            "component" : {
              "const" : "Text"
            },
            "id" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
            },
            "text" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
              "description" : "The text content to display. While simple Markdown formatting is supported (i.e. without HTML, images, or links), utilizing dedicated UI components is generally preferred for a richer and more structured presentation."
            },
            "variant" : {
              "default" : "body",
              "description" : "A hint for the base text style.",
              "enum" : [
                "caption",
                "body"
              ],
              "type" : "string"
            },
            "weight" : {
              "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
              "type" : "number"
            }
          },
          "required" : [
            "component",
            "text"
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - TextField (v0.9)
  public static let textField = AnyComponentAPI(
    name: "TextField",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/Checkable"
            },
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "component" : {
                  "const" : "TextField"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "label" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString",
                  "description" : "The text label for the input field."
                },
                "validationRegexp" : {
                  "description" : "A regular expression used for client-side validation of the input.",
                  "type" : "string"
                },
                "value" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString",
                  "description" : "The value of the text field."
                },
                "variant" : {
                  "default" : "shortText",
                  "description" : "The type of input field to display.",
                  "enum" : [
                    "longText",
                    "number",
                    "shortText",
                    "obscured"
                  ],
                  "type" : "string"
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "label"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - TextField (v1.0)
  public static let textField = AnyComponentAPI(
    name: "TextField",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Checkable"
            },
            {
              "properties" : {
                "@accessibility" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
                },
                "@catalogId" : {
                  "type" : "string"
                },
                "@metadata" : {
                  "additionalProperties" : false,
                  "properties" : {
                    "extensions" : {
                      "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                    }
                  },
                  "type" : "object"
                },
                "component" : {
                  "const" : "TextField"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
                },
                "label" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
                  "description" : "The text label for the input field."
                },
                "placeholder" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
                  "description" : "The placeholder text for the input field."
                },
                "value" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
                  "description" : "The value of the text field."
                },
                "variant" : {
                  "default" : "shortText",
                  "description" : "The type of input field to display.",
                  "enum" : [
                    "longText",
                    "number",
                    "shortText",
                    "obscured"
                  ],
                  "type" : "string"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "label",
                "value"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V09BasicCatalogComponents {
  // MARK: - Video (v0.9)
  public static let video = AnyComponentAPI(
    name: "Video",
    schema: try! Schema(
      instance: """
        {
          "allOf" : [
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "weight" : {
                  "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
                  "type" : "number"
                }
              },
              "type" : "object"
            },
            {
              "properties" : {
                "accessibility" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/AccessibilityAttributes"
                },
                "component" : {
                  "const" : "Video"
                },
                "id" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/ComponentId"
                },
                "url" : {
                  "$ref" : "https://a2ui.org/schemas/v0_9_1/common.json#/$defs/DynamicString",
                  "description" : "The URL of the video to display."
                },
                "weight" : {
                  "type" : "number"
                }
              },
              "required" : [
                "component",
                "url"
              ],
              "type" : "object"
            }
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}

extension V10BasicCatalogComponents {
  // MARK: - Video (v1.0)
  public static let video = AnyComponentAPI(
    name: "Video",
    schema: try! Schema(
      instance: """
        {
          "properties" : {
            "@accessibility" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/AccessibilityAttributes"
            },
            "@catalogId" : {
              "type" : "string"
            },
            "@metadata" : {
              "additionalProperties" : false,
              "properties" : {
                "extensions" : {
                  "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/Extensions"
                }
              },
              "type" : "object"
            },
            "component" : {
              "const" : "Video"
            },
            "id" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/ComponentId"
            },
            "posterUrl" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
              "description" : "The URL of the poster image to display before the video plays."
            },
            "url" : {
              "$ref" : "https://a2ui.org/specification/v1_0/common_types.json#/$defs/DynamicString",
              "description" : "The URL of the video to display."
            },
            "weight" : {
              "description" : "The relative weight of this component within a Row or Column. This is similar to the CSS 'flex-grow' property. Note: this may ONLY be set when the component is a direct descendant of a Row or Column.",
              "type" : "number"
            }
          },
          "required" : [
            "component",
            "url"
          ],
          "type" : "object",
          "unevaluatedProperties" : false
        }
        """,
      remoteSchemas: A2UICommonSchema.allSchemas
    )
  )
}
