#ifndef __SXMLExplorerPRIV__
#define __SXMLExplorerPRIV__

#include "sparsexml.h"

#define SXML_KIND_XML 1
#define SXML_KIND_EXI 2

typedef enum __SXMLExplorerState {
  INITIAL,
  IN_DECLARATION,
  IN_TAG,
  IN_ATTRIBUTE_KEY,
  IN_ATTRIBUTE_VALUE,
  IN_CONTENT,
  IN_COMMENT,
  IN_CDATA,
  IN_ENTITY,
  IN_DOCTYPE,
  IN_ATTRIBUTE_EQUAL
} SXMLExplorerState;

// Part shared by every kind of explorer. Each explorer type starts with it,
// so a pointer to any explorer can be cast to SXMLExplorer* and back.
struct __SXMLExplorer {
  unsigned char kind;          // SXML_KIND_*
  unsigned char heap_allocated; // Created by sxml_make_*explorer()

  char buffer[SXMLElementLength]; // Text handed to the callbacks (always this buffer)
  unsigned int bp;
  unsigned char enable_entity_processing; // Flag to enable/disable entity processing
  unsigned char enable_namespace_processing; // Flag to enable/disable namespace processing
  unsigned char enable_extended_entities; // Flag to enable/disable extended HTML entities
  unsigned char enable_numeric_entities; // Flag to enable/disable numeric character references
  unsigned char dropped;       // Characters that did not fit into the buffer (counts to 3)
  unsigned int consumed;       // Input bytes read by the last run

  SXMLCallback tag_func;
  SXMLCallback content_func;
  SXMLCallback attribute_value_func;
  SXMLCallback attribute_key_func;
  SXMLCallback comment_func;
  void* user_data;
};

// XML explorer: the state machine of sxml_run_explorer()
typedef struct {
  SXMLExplorer base;

  SXMLExplorerState state;
  SXMLExplorerState prev_state; // Previous state for entity processing
  char entity_buffer[32];      // Temporary buffer for entity processing
  unsigned int entity_bp;      // Buffer pointer for entity processing
  char tag_name[SXMLNameLength]; // Last start tag name (for <empty/> elements)
  char last[2];                // Last two characters seen in the current state
  char quote;                  // Quote of the attribute value; in DOCTYPE also '-' (comment), '?' (PI) or 0
  unsigned char self_closing;  // '/' seen inside a start tag
  unsigned char tag_name_truncated; // tag_name is not the whole name
  unsigned char root_seen;     // A start tag was read
  unsigned int depth;          // Open elements
  unsigned int doctype_depth;  // Nesting of [ ] in DOCTYPE internal subset
} SXMLXmlExplorer;

// The EXI explorer (SXMLExiExplorer) is defined in sparsexml.c

#endif
