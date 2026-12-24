#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <stddef.h>

#include "sparsexml-priv.h"

// =============================================================================
// BASIC UTILITY FUNCTIONS
// =============================================================================

// Empty the buffer
static void priv_clear_buffer(SXMLExplorer* explorer) {
  explorer->bp = 0;
  explorer->dropped = 0;
  explorer->buffer[0] = '\0';
}

// Count a character that does not fit into the buffer
static void priv_drop(SXMLExplorer* explorer) {
  if (explorer->dropped < 3) {
    explorer->dropped++;
  }
}

// Append len bytes that belong together (a character) to the buffer. Once
// something did not fit, everything after it is dropped as well, so that
// callbacks receive the beginning of the text without gaps.
static void priv_append(SXMLExplorer* explorer, const char* str, unsigned int len) {
  if (explorer->dropped == 0 && explorer->bp + len < SXMLElementLength) {
    memcpy(explorer->buffer + explorer->bp, str, len);
    explorer->bp += len;
    explorer->buffer[explorer->bp] = '\0';
  } else {
    priv_drop(explorer);
  }
}

// Fill the buffer with head followed by str, truncating if necessary.
// str may point into the buffer itself, so earlier truncation is kept.
static void priv_set_buffer(SXMLExplorer* explorer, const char* head, const char* str) {
  unsigned int head_len = strlen(head);
  unsigned int str_len = strlen(str);

  if (head_len > SXMLElementLength - 1) {
    head_len = SXMLElementLength - 1;
    explorer->dropped = 1;
  }
  if (str_len > SXMLElementLength - 1 - head_len) {
    str_len = SXMLElementLength - 1 - head_len;
    explorer->dropped = 1;
  }
  memmove(explorer->buffer + head_len, str, str_len);
  memcpy(explorer->buffer, head, head_len);
  explorer->bp = head_len + str_len;
  explorer->buffer[explorer->bp] = '\0';
}

// Append a string to the buffer, truncating if necessary
static void priv_add_buffer(SXMLExplorer* explorer, const char* str) {
  while (*str && explorer->bp < SXMLElementLength - 1) {
    explorer->buffer[explorer->bp++] = *str++;
  }
  explorer->buffer[explorer->bp] = '\0';
  if (*str) {
    explorer->dropped = 1;
  }
}

// Remove a UTF-8 sequence that truncation left incomplete at the end of the buffer
static void priv_trim_utf8(SXMLExplorer* explorer) {
  unsigned int start = explorer->bp;
  unsigned int length = 1;
  unsigned char lead;

  // Find the first byte of the last character
  while (start > 0 && explorer->bp - start < 3 && (explorer->buffer[start - 1] & 0xC0) == 0x80) {
    start--;
  }
  if (start == 0) {
    return;
  }
  lead = (unsigned char)explorer->buffer[--start];
  if (lead >= 0xF0) {
    length = 4;
  } else if (lead >= 0xE0) {
    length = 3;
  } else if (lead >= 0xC0) {
    length = 2;
  }
  if (explorer->bp - start < length) {
    explorer->bp = start;
    explorer->buffer[start] = '\0';
  }
}

// Encode a Unicode code point as UTF-8, returns the number of bytes (0 if invalid)
static unsigned int priv_encode_utf8(unsigned long cp, char* out) {
  if (cp < 0x80) {
    out[0] = (char)cp;
    return 1;
  } else if (cp < 0x800) {
    out[0] = (char)(0xC0 | (cp >> 6));
    out[1] = (char)(0x80 | (cp & 0x3F));
    return 2;
  } else if (cp < 0x10000) {
    if (cp >= 0xD800 && cp <= 0xDFFF) return 0;
    out[0] = (char)(0xE0 | (cp >> 12));
    out[1] = (char)(0x80 | ((cp >> 6) & 0x3F));
    out[2] = (char)(0x80 | (cp & 0x3F));
    return 3;
  } else if (cp <= 0x10FFFF) {
    out[0] = (char)(0xF0 | (cp >> 18));
    out[1] = (char)(0x80 | ((cp >> 12) & 0x3F));
    out[2] = (char)(0x80 | ((cp >> 6) & 0x3F));
    out[3] = (char)(0x80 | (cp & 0x3F));
    return 4;
  }
  return 0;
}

static int priv_is_space(char c) {
  return c == ' ' || c == '\t' || c == '\n' || c == '\r';
}

// =============================================================================
// EXPLORER LIFECYCLE MANAGEMENT (all kinds)
// =============================================================================

static void priv_sxml_reset_xml(SXMLXmlExplorer* explorer);
#ifndef SXML_NO_EXI
static void priv_sxml_reset_exi(SXMLExplorer* explorer);
#endif

// Initialise the common part of an explorer of the given kind and size
static SXMLExplorer* priv_init_explorer(void* memory, unsigned int size, unsigned int needed, unsigned char kind) {
  SXMLExplorer* explorer = memory;

  // The memory must be large enough and aligned for the pointers inside
  if (explorer == NULL || size < needed || (uintptr_t)memory % sizeof(void*) != 0) {
    return NULL;
  }
  memset(explorer, 0, needed);
  explorer->kind = kind;
  sxml_reset_explorer(explorer);

  return explorer;
}

// Allocate an explorer from the heap
static SXMLExplorer* priv_make_explorer(SXMLExplorer* (*init)(void*, unsigned int), unsigned int size) {
  void* memory = malloc(size);
  SXMLExplorer* explorer = init(memory, size);

  if (explorer == NULL) {
    free(memory);
    return NULL;
  }
  explorer->heap_allocated = 1;
  return explorer;
}

unsigned int sxml_explorer_size(void) {
  return sizeof(SXMLXmlExplorer);
}

SXMLExplorer* sxml_init_explorer(void* memory, unsigned int size) {
  return priv_init_explorer(memory, size, sizeof(SXMLXmlExplorer), SXML_KIND_XML);
}

SXMLExplorer* sxml_make_explorer(void) {
  return priv_make_explorer(sxml_init_explorer, sizeof(SXMLXmlExplorer));
}

void sxml_destroy_explorer(SXMLExplorer *explorer) {
  if (explorer != NULL && explorer->heap_allocated) {
    free(explorer);
  }
}

void sxml_reset_explorer(SXMLExplorer* explorer) {
  priv_clear_buffer(explorer);
  explorer->consumed = 0;
  if (explorer->kind == SXML_KIND_XML) {
    priv_sxml_reset_xml((SXMLXmlExplorer*)explorer);
  }
#ifndef SXML_NO_EXI
  if (explorer->kind == SXML_KIND_EXI) {
    priv_sxml_reset_exi(explorer);
  }
#endif
}

void sxml_register_func(SXMLExplorer* explorer, SXMLCallback open, SXMLCallback content, SXMLCallback attribute_key, SXMLCallback attribute_value) {
  explorer->tag_func = open;
  explorer->content_func = content;
  explorer->attribute_value_func = attribute_value;
  explorer->attribute_key_func = attribute_key;
}

void sxml_set_user_data(SXMLExplorer* explorer, void* user_data) {
  explorer->user_data = user_data;
}

void* sxml_get_user_data(SXMLExplorer* explorer) {
  return explorer->user_data;
}

unsigned char sxml_is_truncated(SXMLExplorer* explorer) {
  return explorer->dropped != 0;
}

unsigned int sxml_get_consumed(SXMLExplorer* explorer) {
  return explorer->consumed;
}

void sxml_register_comment_func(SXMLExplorer* explorer, SXMLCallback comment) {
  explorer->comment_func = comment;
}

void sxml_enable_entity_processing(SXMLExplorer* explorer, unsigned char enable) {
  explorer->enable_entity_processing = enable;
}

void sxml_enable_namespace_processing(SXMLExplorer* explorer, unsigned char enable) {
  explorer->enable_namespace_processing = enable;
}

void sxml_enable_extended_entities(SXMLExplorer* explorer, unsigned char enable) {
  explorer->enable_extended_entities = enable;
}

void sxml_enable_numeric_entities(SXMLExplorer* explorer, unsigned char enable) {
  explorer->enable_numeric_entities = enable;
}

// =============================================================================
// XML PARSING: ENTITY PROCESSING
// =============================================================================

// Numeric character reference without '&' and ';', e.g. "#65" or "#x41".
// Non-ASCII characters are delivered as UTF-8.
static unsigned char priv_sxml_process_numeric_entity(SXMLExplorer* explorer, const char* entity) {
  const char* p = entity + 1;
  unsigned long codepoint = 0;
  unsigned int base = 10;
  unsigned int len;
  char utf8[4];

  if (*p == 'x' || *p == 'X') {
    base = 16;
    p++;
  }
  for (; *p != '\0'; p++) {
    unsigned int digit;
    if (*p >= '0' && *p <= '9') {
      digit = *p - '0';
    } else if (base == 16 && *p >= 'a' && *p <= 'f') {
      digit = *p - 'a' + 10;
    } else if (base == 16 && *p >= 'A' && *p <= 'F') {
      digit = *p - 'A' + 10;
    } else {
      return SXMLExplorerErrorInvalidEntity;
    }
    codepoint = codepoint * base + digit;
    if (codepoint > 0x10FFFF) {
      return SXMLExplorerErrorInvalidEntity;
    }
  }

  len = priv_encode_utf8(codepoint, utf8);
  if (codepoint == 0 || len == 0) {  // NUL, no digits or a surrogate
    return SXMLExplorerErrorInvalidEntity;
  }
  priv_append(explorer, utf8, len);
  return SXMLExplorerContinue;
}

// Append the replacement text of an entity, given without '&' and ';'
static unsigned char priv_sxml_process_entity(SXMLExplorer* explorer, const char* entity) {
  const char* text = NULL;

  if (strcmp(entity, "lt") == 0) {
    text = "<";
  } else if (strcmp(entity, "gt") == 0) {
    text = ">";
  } else if (strcmp(entity, "amp") == 0) {
    text = "&";
  } else if (strcmp(entity, "quot") == 0) {
    text = "\"";
  } else if (strcmp(entity, "apos") == 0) {
    text = "'";
  } else if (entity[0] == '#' && explorer->enable_numeric_entities) {
    return priv_sxml_process_numeric_entity(explorer, entity);
  } else if (explorer->enable_extended_entities) {
    // Common HTML entities, replaced with ASCII approximations
    if (strcmp(entity, "nbsp") == 0) {
      text = " ";
    } else if (strcmp(entity, "copy") == 0) {
      text = "(c)";
    } else if (strcmp(entity, "reg") == 0) {
      text = "(R)";
    } else if (strcmp(entity, "trade") == 0) {
      text = "(TM)";
    } else if (strcmp(entity, "euro") == 0) {
      text = "E";
    } else if (strcmp(entity, "pound") == 0) {
      text = "#";
    }
  }

  if (text == NULL) {
    return SXMLExplorerErrorInvalidEntity;
  }
  priv_append(explorer, text, strlen(text));
  return SXMLExplorerContinue;
}

// =============================================================================
// EVENT DELIVERY (shared by the XML parser and the EXI decoder)
// =============================================================================

// Deliver text to a callback. Callbacks always receive explorer->buffer, so
// they never see (or modify) the input or the EXI string tables.
static unsigned char priv_emit(SXMLExplorer* explorer, SXMLCallback func, const char* text) {
  if (func == NULL) {
    return SXMLExplorerContinue;
  }
  if (text != explorer->buffer) {
    priv_clear_buffer(explorer);
    priv_set_buffer(explorer, "", text);
  }
  if (explorer->dropped) {
    priv_trim_utf8(explorer);
  }
  return func(explorer, explorer->buffer);
}

// Deliver a start ("name") or end ("/name") tag. The namespace prefix is
// either part of name ("ns:tag") or given separately (NULL if unknown), and
// is removed when namespace processing is enabled.
static unsigned char priv_emit_tag(SXMLExplorer* explorer, unsigned char end_tag, const char* prefix, const char* name) {
  if (explorer->enable_namespace_processing) {
    const char* colon_pos = strchr(name, ':');
    if (colon_pos != NULL) {
      name = colon_pos + 1;
    }
    prefix = NULL;
  }

  if (prefix != NULL && prefix[0] != '\0') {
    priv_set_buffer(explorer, end_tag ? "/" : "", prefix);
    priv_add_buffer(explorer, ":");
    priv_add_buffer(explorer, name);
  } else {
    priv_set_buffer(explorer, end_tag ? "/" : "", name);
  }
  return priv_emit(explorer, explorer->tag_func, explorer->buffer);
}

// Map the last callback result to the value returned by sxml_run_explorer*()
static unsigned char priv_result(unsigned char result) {
  if (result == SXMLExplorerContinue) {
    return SXMLExplorerComplete;
  }
  if (result == SXMLExplorerStop) {
    return SXMLExplorerInterrupted;
  }
  return result;
}

// =============================================================================
// XML PARSING: STATE MANAGEMENT
// =============================================================================

static unsigned char priv_sxml_change_explorer_state(SXMLXmlExplorer* explorer, SXMLExplorerState state) {
  unsigned char ret = SXMLExplorerContinue;
  SXMLExplorerState from = explorer->state;

  if (from == IN_ATTRIBUTE_VALUE && state == IN_ATTRIBUTE_KEY) {
    // Attribute values are reported even when empty
    ret = priv_emit(&explorer->base, explorer->base.attribute_value_func, explorer->base.buffer);
  } else if (explorer->base.bp > 0) {
    if (from == IN_TAG && (state == IN_CONTENT || state == IN_ATTRIBUTE_KEY)) {
      unsigned char end_tag = explorer->base.buffer[0] == '/';
      if (!end_tag) {
        // Remember the start tag to report the end of an <empty/> element
        unsigned int i;
        for (i = 0; i < SXMLNameLength - 1 && explorer->base.buffer[i] != '\0'; i++) {
          explorer->tag_name[i] = explorer->base.buffer[i];
        }
        explorer->tag_name[i] = '\0';
        explorer->tag_name_truncated = explorer->base.dropped || explorer->base.buffer[i] != '\0';
        explorer->depth++;
        explorer->root_seen = 1;
      } else if (explorer->depth > 0) {
        explorer->depth--;
      }
      ret = priv_emit_tag(&explorer->base, end_tag, NULL, explorer->base.buffer + end_tag);
    } else if (((from == IN_CONTENT || from == INITIAL) && state == IN_TAG) ||
               (from == IN_CDATA && state == IN_CONTENT)) {
      ret = priv_emit(&explorer->base, explorer->base.content_func, explorer->base.buffer);
    } else if (from == IN_ATTRIBUTE_KEY && state == IN_ATTRIBUTE_EQUAL) {
      ret = priv_emit(&explorer->base, explorer->base.attribute_key_func, explorer->base.buffer);
    } else if (from == IN_COMMENT && state == IN_CONTENT) {
      ret = priv_emit(&explorer->base, explorer->base.comment_func, explorer->base.buffer);
    }
  }

  priv_clear_buffer(&explorer->base);
  explorer->last[0] = explorer->last[1] = '\0';

  explorer->state = state;

  return ret;
}

// Report the end of an <empty/> element
static unsigned char priv_sxml_emit_self_closing(SXMLXmlExplorer* explorer) {
  unsigned char ret = SXMLExplorerContinue;

  explorer->self_closing = 0;
  if (explorer->tag_name[0] != '\0') {
    if (explorer->depth > 0) {
      explorer->depth--;
    }
    explorer->base.dropped = explorer->tag_name_truncated;
    ret = priv_emit_tag(&explorer->base, 1, NULL, explorer->tag_name);
    priv_clear_buffer(&explorer->base);
  }
  return ret;
}

// Remove the first two characters of the terminator ("-->" or "]]>") from the
// end of the buffer or from the dropped characters
static void priv_sxml_strip_terminator(SXMLExplorer* explorer) {
  unsigned char dropped = explorer->dropped < 2 ? explorer->dropped : 2;
  explorer->dropped -= dropped;
  explorer->bp -= 2 - dropped;
  explorer->buffer[explorer->bp] = '\0';
}

static void priv_sxml_begin_entity(SXMLXmlExplorer* explorer) {
  explorer->prev_state = explorer->state;
  explorer->state = IN_ENTITY;
  explorer->entity_bp = 0;
  explorer->entity_buffer[0] = '\0';
}

// =============================================================================
// XML MAIN PARSER
// =============================================================================

// Feed one character to the state machine. All state lives in the explorer,
// so documents can be split at any position across sxml_run_explorer() calls.
static unsigned char priv_sxml_feed_char(SXMLXmlExplorer* explorer, char c) {
  unsigned char ret = SXMLExplorerContinue;

  switch (explorer->state) {
    case INITIAL:
    case IN_CONTENT:
      if (c == '<') {
        return priv_sxml_change_explorer_state(explorer, IN_TAG);
      }
      if (c == '&' && explorer->base.enable_entity_processing) {
        priv_sxml_begin_entity(explorer);
        return SXMLExplorerContinue;
      }
      break;

    case IN_TAG:
      if (explorer->base.bp == 0) {
        explorer->self_closing = 0;
        if (c == '?') {
          // XML declaration or processing instruction
          explorer->state = IN_DECLARATION;
          return SXMLExplorerContinue;
        }
        if (priv_is_space(c)) {
          return SXMLExplorerContinue;
        }
      }
      if ((explorer->base.bp == 0 && c == '!') || explorer->base.buffer[0] == '!') {
        // Markup declaration: comment, CDATA section or DOCTYPE
        priv_append(&explorer->base, &c, 1);
        if (strcmp(explorer->base.buffer, "!--") == 0) {
          return priv_sxml_change_explorer_state(explorer, IN_COMMENT);
        } else if (strcmp(explorer->base.buffer, "![CDATA[") == 0) {
          return priv_sxml_change_explorer_state(explorer, IN_CDATA);
        } else if (strcmp(explorer->base.buffer, "!DOCTYPE") == 0) {
          explorer->doctype_depth = 0;
          explorer->quote = '\0';
          return priv_sxml_change_explorer_state(explorer, IN_DOCTYPE);
        } else if (c == '>') {
          // Unknown declaration, skip it
          return priv_sxml_change_explorer_state(explorer, IN_CONTENT);
        }
        return SXMLExplorerContinue;
      }
      if (c == '>') {
        return priv_sxml_change_explorer_state(explorer, IN_CONTENT);
      }
      if (priv_is_space(c)) {
        return priv_sxml_change_explorer_state(explorer, IN_ATTRIBUTE_KEY);
      }
      if (c == '/' && explorer->base.bp > 0) {
        ret = priv_sxml_change_explorer_state(explorer, IN_ATTRIBUTE_KEY);
        explorer->self_closing = 1;
        return ret;
      }
      break;

    case IN_ATTRIBUTE_KEY:
      if (c == '>') {
        ret = priv_sxml_change_explorer_state(explorer, IN_CONTENT);
        if (ret == SXMLExplorerContinue && explorer->self_closing) {
          ret = priv_sxml_emit_self_closing(explorer);
        }
        return ret;
      }
      if (c == '/') {
        explorer->self_closing = 1;
        return SXMLExplorerContinue;
      }
      if (c == '=') {
        return priv_sxml_change_explorer_state(explorer, IN_ATTRIBUTE_EQUAL);
      }
      if (priv_is_space(c)) {
        return SXMLExplorerContinue;
      }
      explorer->self_closing = 0;
      break;

    case IN_ATTRIBUTE_EQUAL:
      if (c == '"' || c == '\'') {
        explorer->quote = c;
        explorer->state = IN_ATTRIBUTE_VALUE;
      } else if (c == '>') {
        // Attribute without value
        return priv_sxml_change_explorer_state(explorer, IN_CONTENT);
      }
      return SXMLExplorerContinue;

    case IN_ATTRIBUTE_VALUE:
      if (c == explorer->quote) {
        return priv_sxml_change_explorer_state(explorer, IN_ATTRIBUTE_KEY);
      }
      if (c == '&' && explorer->base.enable_entity_processing) {
        priv_sxml_begin_entity(explorer);
        return SXMLExplorerContinue;
      }
      break;

    case IN_DECLARATION:
      if (c == '>' && explorer->last[1] == '?') {
        return priv_sxml_change_explorer_state(explorer, IN_CONTENT);
      }
      break;

    case IN_COMMENT:
      if (c == '>' && explorer->last[0] == '-' && explorer->last[1] == '-') {
        priv_sxml_strip_terminator(&explorer->base);
        return priv_sxml_change_explorer_state(explorer, IN_CONTENT);
      }
      break;

    case IN_CDATA:
      if (c == '>' && explorer->last[0] == ']' && explorer->last[1] == ']') {
        priv_sxml_strip_terminator(&explorer->base);
        return priv_sxml_change_explorer_state(explorer, IN_CONTENT);
      }
      break;

    case IN_ENTITY:
      if (c == ';') {
        explorer->entity_buffer[explorer->entity_bp] = '\0';
        explorer->state = explorer->prev_state;
        return priv_sxml_process_entity(&explorer->base, explorer->entity_buffer);
      }
      if (c == '<' || c == '&' || priv_is_space(c) ||
          explorer->entity_bp >= sizeof(explorer->entity_buffer) - 1) {
        return SXMLExplorerErrorInvalidEntity;
      }
      explorer->entity_buffer[explorer->entity_bp++] = c;
      return SXMLExplorerContinue;

    case IN_DOCTYPE:
      if (explorer->quote != '\0') {
        // Brackets in literals, comments and processing instructions do not count
        if (explorer->quote == '-') {
          if (c == '>' && explorer->last[0] == '-' && explorer->last[1] == '-') {
            explorer->quote = '\0';
          }
        } else if (explorer->quote == '?') {
          if (c == '>' && explorer->last[1] == '?') {
            explorer->quote = '\0';
          }
        } else if (c == explorer->quote) {
          explorer->quote = '\0';
        }
      } else if (c == '"' || c == '\'' ||
                 (c == '?' && explorer->last[1] == '<') ||
                 (c == '-' && explorer->last[0] == '!' && explorer->last[1] == '-')) {
        explorer->quote = c;
      } else if (c == '[') {
        explorer->doctype_depth++;
      } else if (c == ']' && explorer->doctype_depth > 0) {
        explorer->doctype_depth--;
      } else if (c == '>' && explorer->doctype_depth == 0) {
        return priv_sxml_change_explorer_state(explorer, IN_CONTENT);
      }
      break;
  }

  if (explorer->base.bp < SXMLElementLength - 1 && explorer->base.dropped == 0) {
    // Same as priv_append(), but this runs for almost every character
    explorer->base.buffer[explorer->base.bp++] = c;
    explorer->base.buffer[explorer->base.bp] = '\0';
  } else {
    priv_drop(&explorer->base);
  }
  explorer->last[0] = explorer->last[1];
  explorer->last[1] = c;

  return ret;
}

static void priv_sxml_reset_xml(SXMLXmlExplorer* explorer) {
  explorer->state = INITIAL;
  explorer->prev_state = INITIAL;
  explorer->entity_bp = 0;
  explorer->entity_buffer[0] = '\0';
  explorer->tag_name[0] = '\0';
  explorer->last[0] = explorer->last[1] = '\0';
  explorer->quote = '"';
  explorer->self_closing = 0;
  explorer->doctype_depth = 0;
  explorer->depth = 0;
  explorer->root_seen = 0;
}

unsigned char sxml_run_explorer(SXMLExplorer* base, const char* xml) {
  SXMLXmlExplorer* explorer = (SXMLXmlExplorer*)base;
  unsigned char result = SXMLExplorerContinue;
  const char* p = xml;

  if (base == NULL) {
    return SXMLExplorerErrorMalformedXML;
  }
  base->consumed = 0;
  if (xml == NULL) {
    return SXMLExplorerErrorMalformedXML;
  }
  if (base->kind != SXML_KIND_XML) {
    return SXMLExplorerErrorUnsupported;
  }

  while (*p != '\0' && result == SXMLExplorerContinue) {
    result = priv_sxml_feed_char(explorer, *p++);
  }
  base->consumed = (unsigned int)(p - xml);

  return priv_result(result);
}

unsigned char sxml_finish(SXMLExplorer* base) {
  SXMLXmlExplorer* explorer = (SXMLXmlExplorer*)base;

  if (base == NULL) {
    return SXMLExplorerErrorMalformedXML;
  }
  if (base->kind != SXML_KIND_XML) {
    return SXMLExplorerErrorUnsupported;
  }
  if (explorer->state != IN_CONTENT || explorer->depth > 0 || !explorer->root_seen) {
    return SXMLExplorerErrorMalformedXML;
  }
  return SXMLExplorerComplete;
}

// =============================================================================
// EXI SUPPORT: SCHEMA-LESS DECODER
// =============================================================================
//
// Decodes W3C EXI 1.0 streams that were encoded without a schema, using the
// built-in document and element grammars (spec section 8.4) together with
// grammar learning and the string table (section 7.3). Supported are
// bit-packed and byte-aligned streams with the fidelity options set by
// sxml_set_exi_options(). EXI options embedded in the header, compression,
// pre-compression and self-contained elements are not supported.
// Define SXML_NO_EXI to leave the decoder out of XML-only builds.

#ifdef SXML_NO_EXI

unsigned int sxml_exi_explorer_size(void) {
  return 0;
}

SXMLExplorer* sxml_init_exi_explorer(void* memory, unsigned int size) {
  (void)memory;
  (void)size;
  return NULL;
}

SXMLExplorer* sxml_make_exi_explorer(void) {
  return NULL;
}

void sxml_set_exi_options(SXMLExplorer* explorer, unsigned char options) {
  (void)explorer;
  (void)options;
}

void sxml_set_exi_workspace(SXMLExplorer* explorer, void* workspace, unsigned int size) {
  (void)explorer;
  (void)workspace;
  (void)size;
}

unsigned char sxml_run_explorer_exi(SXMLExplorer* explorer, const unsigned char* exi, unsigned int len) {
  (void)explorer;
  (void)exi;
  (void)len;
  return SXMLExplorerErrorUnsupported;
}

#else

typedef struct ExiNode ExiNode;
typedef struct ExiProd ExiProd;
typedef struct ExiQName ExiQName;
typedef struct ExiUri ExiUri;

struct ExiNode {         // Entry of a string table partition
  ExiNode* next;
  const char* str;
};

enum { EXI_PROD_SE, EXI_PROD_AT, EXI_PROD_CH, EXI_PROD_EE };

struct ExiProd {         // Learned production
  ExiProd* next;
  ExiQName* qname;
  unsigned char type;
};

typedef struct {
  ExiProd* prods;        // Newest first, so the list position is the event code
  unsigned int count;
  unsigned char learned_ch;
} ExiGrammar;

struct ExiQName {
  ExiQName* next;
  ExiUri* uri;
  unsigned int id;
  const char* local;
  ExiGrammar start_tag;  // Built-in element grammar: StartTagContent
  ExiGrammar content;    // Built-in element grammar: ElementContent
  unsigned char ready;
  unsigned char learned_ee;
  unsigned char learned_xsi_type;
  ExiNode* values;       // Local value partition
  unsigned int value_count;
};

struct ExiUri {
  ExiUri* next;
  unsigned int id;
  ExiQName* names;
  unsigned int name_count;
  ExiNode* prefixes;
  unsigned int prefix_count;
};

typedef struct {
  ExiQName* qname;
  const char* prefix;    // NULL if prefixes are not preserved or unknown
  unsigned char in_content;
  unsigned char tag_pending; // Start tag not reported yet (NS may follow)
} ExiFrame;

// EXI explorer: everything sxml_run_explorer_exi() needs lives here.
// Fields from `data` on describe the current run and are cleared by a reset.
typedef struct {
  SXMLExplorer base;

  unsigned char options;      // SXML_EXI_* flags
  void* workspace;            // Caller-provided workspace (optional)
  unsigned int workspace_size;

  const unsigned char* data;
  unsigned int len;
  unsigned int pos;
  unsigned int bit;
  unsigned char* arena;       // Workspace in use (caller-provided or malloc)
  unsigned int arena_size;
  unsigned int arena_used;
  ExiUri* uris;
  unsigned int uri_count;
  ExiNode* values;            // Global value partition
  unsigned int value_count;
  ExiFrame* stack;
  unsigned int depth;
  unsigned char error;
} SXMLExiExplorer;

static const char* const exi_xml_names[] = {"base", "id", "lang", "space"};
static const char* const exi_xsi_names[] = {"nil", "type"};

static void* exi_alloc(SXMLExiExplorer* d, unsigned int size) {
  uintptr_t base = (uintptr_t)d->arena;
  uintptr_t start = (base + d->arena_used + sizeof(void*) - 1) & ~(uintptr_t)(sizeof(void*) - 1);
  unsigned int offset = (unsigned int)(start - base);

  if (d->error) {
    return NULL;
  }
  if (offset > d->arena_size || size > d->arena_size - offset) {
    d->error = SXMLExplorerErrorBufferOverflow;
    return NULL;
  }
  d->arena_used = offset + size;
  memset(d->arena + offset, 0, size);
  return d->arena + offset;
}

// Number of bits needed to represent n distinct values
static unsigned int exi_bits_for(unsigned int n) {
  unsigned int bits = 0;
  if (n <= 1) {
    return 0;
  }
  n--;
  while (n) {
    bits++;
    n >>= 1;
  }
  return bits;
}

static unsigned int exi_read_raw_bits(SXMLExiExplorer* d, unsigned int n) {
  unsigned int value = 0;
  while (n--) {
    if (d->pos >= d->len) {
      d->error = SXMLExplorerErrorMalformedXML;
      return 0;
    }
    value = (value << 1) | ((d->data[d->pos] >> (7 - d->bit)) & 1);
    if (++d->bit == 8) {
      d->bit = 0;
      d->pos++;
    }
  }
  return value;
}

// n-bit unsigned integer (spec 7.1.9)
static unsigned int exi_read_bits(SXMLExiExplorer* d, unsigned int n) {
  unsigned int value = 0;
  unsigned int shift;

  if (d->error) {
    return 0;
  }
  if (!(d->options & SXML_EXI_BYTE_ALIGNED)) {
    return exi_read_raw_bits(d, n);
  }
  for (shift = 0; shift < n; shift += 8) {
    if (d->pos >= d->len) {
      d->error = SXMLExplorerErrorMalformedXML;
      return 0;
    }
    value |= (unsigned int)d->data[d->pos++] << shift;
  }
  return value;
}

static unsigned int exi_read_boolean(SXMLExiExplorer* d) {
  return exi_read_bits(d, (d->options & SXML_EXI_BYTE_ALIGNED) ? 8 : 1) != 0;
}

// Unsigned integer (spec 7.1.6), limited to 32 bits. Not an unsigned int,
// which cannot hold every Unicode character on 16-bit targets.
static uint32_t exi_read_uint(SXMLExiExplorer* d) {
  uint32_t value = 0;
  unsigned int shift = 0;
  unsigned int octet;

  do {
    octet = exi_read_bits(d, 8);
    if (shift > 28 || (shift == 28 && (octet & 0x70))) {
      d->error = SXMLExplorerErrorMalformedXML;
    }
    if (d->error) {
      return 0;
    }
    value |= (uint32_t)(octet & 0x7F) << shift;
    shift += 7;
  } while (octet & 0x80);

  return value;
}

// Read `count` characters as UTF-8. Strings that enter a string table are
// kept in the workspace, others are written to the explorer buffer.
static char* exi_read_chars(SXMLExiExplorer* d, uint32_t count, unsigned char keep) {
  char* out;
  unsigned int cap;
  unsigned int n = 0;
  char utf8[4];

  if (keep) {
    out = exi_alloc(d, 1);
    if (out == NULL) {
      return NULL;
    }
    cap = d->arena_size - (unsigned int)((unsigned char*)out - d->arena);
  } else {
    priv_clear_buffer(&d->base);
    out = d->base.buffer;
    cap = SXMLElementLength;
  }

  while (count-- > 0) {
    uint32_t codepoint = exi_read_uint(d);
    unsigned int k = priv_encode_utf8(codepoint, utf8);
    if (d->error) {
      return NULL;
    }
    if (k == 0 || codepoint == 0) {
      d->error = SXMLExplorerErrorMalformedXML;
      return NULL;
    }
    if (n + k < cap) {
      memcpy(out + n, utf8, k);
      n += k;
    } else if (keep) {
      d->error = SXMLExplorerErrorBufferOverflow;
      return NULL;
    } else {
      cap = 0;  // Truncated: drop the remaining characters as well
      d->base.dropped = 1;
    }
  }
  out[n] = '\0';

  if (keep) {
    d->arena_used += n;
  } else {
    d->base.bp = n;
  }
  return out;
}

static char* exi_read_string(SXMLExiExplorer* d, unsigned char keep) {
  uint32_t count = exi_read_uint(d);
  if (d->error) {
    return NULL;
  }
  return exi_read_chars(d, count, keep);
}

static void exi_add_prefix(SXMLExiExplorer* d, ExiUri* uri, const char* prefix) {
  ExiNode* node = exi_alloc(d, sizeof(ExiNode));
  if (node != NULL) {
    node->str = prefix;
    node->next = uri->prefixes;
    uri->prefixes = node;
    uri->prefix_count++;
  }
}

static ExiUri* exi_add_uri(SXMLExiExplorer* d, const char* prefix) {
  ExiUri* uri = exi_alloc(d, sizeof(ExiUri));
  if (uri != NULL) {
    uri->id = d->uri_count++;
    uri->next = d->uris;
    d->uris = uri;
    if (prefix != NULL) {
      exi_add_prefix(d, uri, prefix);
    }
  }
  return uri;
}

static ExiQName* exi_add_qname(SXMLExiExplorer* d, ExiUri* uri, const char* local) {
  ExiQName* qname = exi_alloc(d, sizeof(ExiQName));
  if (qname != NULL) {
    qname->uri = uri;
    qname->id = uri->name_count++;
    qname->local = local;
    qname->next = uri->names;
    uri->names = qname;
  }
  return qname;
}

static const char* exi_find_string(SXMLExiExplorer* d, ExiNode* list, unsigned int count, unsigned int id) {
  if (id >= count) {
    d->error = SXMLExplorerErrorMalformedXML;
    return NULL;
  }
  for (id = count - 1 - id; id > 0; id--) {
    list = list->next;
  }
  return list->str;
}

static ExiUri* exi_decode_uri(SXMLExiExplorer* d) {
  unsigned int id = exi_read_bits(d, exi_bits_for(d->uri_count + 1));
  ExiUri* uri;

  if (d->error) {
    return NULL;
  }
  if (id == 0) {
    // URI miss: only the table size matters, the string is not reported
    if (exi_read_string(d, 0) == NULL) {
      return NULL;
    }
    return exi_add_uri(d, NULL);
  }
  id--;
  if (id >= d->uri_count) {
    d->error = SXMLExplorerErrorMalformedXML;
    return NULL;
  }
  for (uri = d->uris; uri->id != id; uri = uri->next);
  return uri;
}

static ExiQName* exi_decode_local_name(SXMLExiExplorer* d, ExiUri* uri) {
  uint32_t length = exi_read_uint(d);
  unsigned int id;
  ExiQName* qname;

  if (d->error) {
    return NULL;
  }
  if (length > 0) {
    const char* local = exi_read_chars(d, length - 1, 1);
    return local ? exi_add_qname(d, uri, local) : NULL;
  }
  id = exi_read_bits(d, exi_bits_for(uri->name_count));
  if (d->error) {
    return NULL;
  }
  if (id >= uri->name_count) {
    d->error = SXMLExplorerErrorMalformedXML;
    return NULL;
  }
  for (qname = uri->names; qname->id != id; qname = qname->next);
  return qname;
}

static ExiQName* exi_decode_qname(SXMLExiExplorer* d) {
  ExiUri* uri = exi_decode_uri(d);
  return uri ? exi_decode_local_name(d, uri) : NULL;
}

// Prefix of a QName, only present when prefixes are preserved.
// Returns NULL when prefixes are not preserved or the prefix is unknown.
static const char* exi_decode_qname_prefix(SXMLExiExplorer* d, ExiQName* qname) {
  ExiUri* uri = qname->uri;
  unsigned int id = 0;

  if (!(d->options & SXML_EXI_PRESERVE_PREFIXES)) {
    return NULL;
  }
  if (uri->id == 0) {
    return "";
  }
  if (uri->prefix_count == 0) {
    return NULL;  // Declared by a following NS event
  }
  if (uri->prefix_count > 1) {
    id = exi_read_bits(d, exi_bits_for(uri->prefix_count));
  }
  return d->error ? NULL : exi_find_string(d, uri->prefixes, uri->prefix_count, id);
}

// NS event, sets the prefix of the current element when local-element-ns is true
static void exi_decode_namespace_declaration(SXMLExiExplorer* d, ExiFrame* frame) {
  ExiUri* uri = exi_decode_uri(d);
  unsigned int id;
  const char* prefix;

  if (uri == NULL) {
    return;
  }
  id = exi_read_bits(d, exi_bits_for(uri->prefix_count + 1));
  if (d->error) {
    return;
  }
  if (id == 0) {
    prefix = exi_read_string(d, 1);
    if (prefix != NULL) {
      exi_add_prefix(d, uri, prefix);
    }
  } else {
    prefix = exi_find_string(d, uri->prefixes, uri->prefix_count, id - 1);
  }
  if (exi_read_boolean(d) && prefix != NULL && !d->error) {
    frame->prefix = prefix;
  }
}

// String value with the string table (spec 7.3.3)
static const char* exi_decode_value(SXMLExiExplorer* d, ExiQName* context) {
  uint32_t kind = exi_read_uint(d);
  const char* value;
  ExiNode* global;
  ExiNode* local;

  if (d->error) {
    return NULL;
  }
  if (kind == 0) {
    unsigned int id = exi_read_bits(d, exi_bits_for(context->value_count));
    return d->error ? NULL : exi_find_string(d, context->values, context->value_count, id);
  }
  if (kind == 1) {
    unsigned int id = exi_read_bits(d, exi_bits_for(d->value_count));
    return d->error ? NULL : exi_find_string(d, d->values, d->value_count, id);
  }
  if (kind == 2) {
    return "";  // Empty strings are not added to the table
  }

  value = exi_read_chars(d, kind - 2, 1);
  global = exi_alloc(d, sizeof(ExiNode));
  local = exi_alloc(d, sizeof(ExiNode));
  if (value == NULL || global == NULL || local == NULL) {
    return NULL;
  }
  global->str = local->str = value;
  global->next = d->values;
  d->values = global;
  d->value_count++;
  local->next = context->values;
  context->values = local;
  context->value_count++;
  return value;
}

static void exi_learn(SXMLExiExplorer* d, ExiGrammar* grammar, unsigned char type, ExiQName* qname) {
  ExiProd* prod = exi_alloc(d, sizeof(ExiProd));
  if (prod != NULL) {
    prod->type = type;
    prod->qname = qname;
    prod->next = grammar->prods;
    grammar->prods = prod;
    grammar->count++;
  }
}

// Report "prefix:local" (or "local") to an attribute callback
static unsigned char exi_emit_qname(SXMLExiExplorer* d, SXMLCallback func, const char* prefix, const char* local) {
  SXMLExplorer* explorer = &d->base;

  if (prefix != NULL && prefix[0] != '\0') {
    priv_clear_buffer(explorer);
    priv_set_buffer(explorer, "", prefix);
    priv_add_buffer(explorer, ":");
    priv_add_buffer(explorer, local);
    local = explorer->buffer;
  }
  return priv_emit(explorer, func, local);
}

// Report the start tag once the NS events that may set its prefix are read
static unsigned char exi_flush_start_tag(SXMLExiExplorer* d, ExiFrame* frame) {
  if (!frame->tag_pending) {
    return SXMLExplorerContinue;
  }
  frame->tag_pending = 0;
  priv_clear_buffer(&d->base);
  return priv_emit_tag(&d->base, 0, frame->prefix, frame->qname->local);
}

static unsigned char exi_start_element(SXMLExiExplorer* d, ExiQName* qname) {
  ExiFrame* frame;

  if (qname == NULL) {
    return SXMLExplorerContinue;
  }
  if (d->depth >= SXML_EXI_MAX_DEPTH) {
    d->error = SXMLExplorerErrorBufferOverflow;
    return SXMLExplorerContinue;
  }
  if (!qname->ready) {
    // ElementContent starts with EE on the first level
    exi_learn(d, &qname->content, EXI_PROD_EE, NULL);
    qname->ready = 1;
  }
  frame = &d->stack[d->depth++];
  frame->qname = qname;
  frame->prefix = exi_decode_qname_prefix(d, qname);
  frame->in_content = 0;
  frame->tag_pending = 1;
  return SXMLExplorerContinue;
}

static unsigned char exi_end_element(SXMLExiExplorer* d) {
  ExiFrame* frame = &d->stack[--d->depth];
  priv_clear_buffer(&d->base);
  return priv_emit_tag(&d->base, 1, frame->prefix, frame->qname->local);
}

static unsigned char exi_attribute(SXMLExiExplorer* d, ExiQName* qname) {
  const char* prefix;
  const char* value;
  const char* value_prefix = NULL;
  unsigned char ret;

  if (qname == NULL) {
    return SXMLExplorerContinue;
  }
  prefix = exi_decode_qname_prefix(d, qname);

  if (qname->uri->id == 2 && qname->id == 1 && !(d->options & SXML_EXI_PRESERVE_LEXICAL_VALUES)) {
    // xsi:type carries a QName
    ExiQName* type = exi_decode_qname(d);
    if (type == NULL) {
      return SXMLExplorerContinue;
    }
    value_prefix = exi_decode_qname_prefix(d, type);
    value = type->local;
  } else {
    value = exi_decode_value(d, qname);
  }
  if (value == NULL || d->error) {
    return SXMLExplorerContinue;
  }

  ret = exi_emit_qname(d, d->base.attribute_key_func, prefix, qname->local);
  if (ret != SXMLExplorerContinue) {
    return ret;
  }
  return exi_emit_qname(d, d->base.attribute_value_func, value_prefix, value);
}

static unsigned char exi_characters(SXMLExiExplorer* d, ExiQName* context) {
  const char* value = exi_decode_value(d, context);
  if (value == NULL || value[0] == '\0') {
    return SXMLExplorerContinue;
  }
  return priv_emit(&d->base, d->base.content_func, value);
}

// Third level events: CM and PI
static unsigned char exi_misc(SXMLExiExplorer* d) {
  unsigned char comments = (d->options & SXML_EXI_PRESERVE_COMMENTS) != 0;
  unsigned char pis = (d->options & SXML_EXI_PRESERVE_PIS) != 0;
  unsigned int code = exi_read_bits(d, exi_bits_for(comments + pis));

  if (d->error) {
    return SXMLExplorerContinue;
  }
  if (comments && code == 0) {
    if (exi_read_string(d, 0) == NULL) {
      return SXMLExplorerContinue;
    }
    if (d->base.bp == 0) {
      return SXMLExplorerContinue;
    }
    return priv_emit(&d->base, d->base.comment_func, d->base.buffer);
  }
  if (pis) {
    exi_read_string(d, 0);  // target
    exi_read_string(d, 0);  // data
    return SXMLExplorerContinue;
  }
  d->error = SXMLExplorerErrorMalformedXML;
  return SXMLExplorerContinue;
}

static void exi_doctype(SXMLExiExplorer* d) {
  int i;
  for (i = 0; i < 4 && !d->error; i++) {
    exi_read_string(d, 0);  // name, public, system, text
  }
}

// Second level events of StartTagContent and ElementContent
static unsigned char exi_undeclared_event(SXMLExiExplorer* d, ExiFrame* frame, ExiGrammar* grammar) {
  unsigned char prefixes = (d->options & SXML_EXI_PRESERVE_PREFIXES) != 0;
  unsigned char dtd = (d->options & SXML_EXI_PRESERVE_DTD) != 0;
  unsigned char misc = (d->options & (SXML_EXI_PRESERVE_COMMENTS | SXML_EXI_PRESERVE_PIS)) != 0;
  ExiQName* qname = frame->qname;
  unsigned int code;
  unsigned char ret;

  if (!frame->in_content) {
    code = exi_read_bits(d, exi_bits_for(4 + prefixes + dtd + misc));
    if (d->error) {
      return SXMLExplorerContinue;
    }
    if (prefixes && code == 2) {
      // NS, may still set the prefix of the pending start tag
      exi_decode_namespace_declaration(d, frame);
      return SXMLExplorerContinue;
    }
    ret = exi_flush_start_tag(d, frame);
    if (ret != SXMLExplorerContinue) {
      return ret;
    }
    if (code == 0) {
      // EE
      if (!qname->learned_ee) {
        exi_learn(d, grammar, EXI_PROD_EE, NULL);
        qname->learned_ee = 1;
      }
      return exi_end_element(d);
    }
    if (code == 1) {
      // AT(*), xsi:type is learned only once
      ExiQName* at = exi_decode_qname(d);
      if (at == NULL) {
        return SXMLExplorerContinue;
      }
      if (at->uri->id == 2 && at->id == 1) {
        if (!qname->learned_xsi_type) {
          exi_learn(d, grammar, EXI_PROD_AT, at);
          qname->learned_xsi_type = 1;
        }
      } else {
        exi_learn(d, grammar, EXI_PROD_AT, at);
      }
      return exi_attribute(d, at);
    }
    code -= 2 + prefixes;
  } else {
    code = exi_read_bits(d, exi_bits_for(2 + dtd + misc));
    if (d->error) {
      return SXMLExplorerContinue;
    }
  }

  if (code == 0) {
    // SE(*)
    ExiQName* se = exi_decode_qname(d);
    if (se == NULL) {
      return SXMLExplorerContinue;
    }
    exi_learn(d, grammar, EXI_PROD_SE, se);
    frame->in_content = 1;
    return exi_start_element(d, se);
  }
  if (code == 1) {
    // CH
    if (!grammar->learned_ch) {
      exi_learn(d, grammar, EXI_PROD_CH, NULL);
      grammar->learned_ch = 1;
    }
    frame->in_content = 1;
    return exi_characters(d, qname);
  }
  code -= 2;
  if (dtd) {
    if (code == 0) {
      // ER
      exi_read_string(d, 0);
      frame->in_content = 1;
      return SXMLExplorerContinue;
    }
    code--;
  }
  if (misc && code == 0) {
    frame->in_content = 1;
    return exi_misc(d);
  }
  d->error = SXMLExplorerErrorMalformedXML;
  return SXMLExplorerContinue;
}

static unsigned char exi_element_event(SXMLExiExplorer* d) {
  ExiFrame* frame = &d->stack[d->depth - 1];
  ExiGrammar* grammar = frame->in_content ? &frame->qname->content : &frame->qname->start_tag;
  unsigned int code = exi_read_bits(d, exi_bits_for(grammar->count + 1));
  ExiProd* prod;
  unsigned char ret;

  if (d->error) {
    return SXMLExplorerContinue;
  }
  if (code >= grammar->count) {
    return exi_undeclared_event(d, frame, grammar);
  }
  ret = exi_flush_start_tag(d, frame);
  if (ret != SXMLExplorerContinue) {
    return ret;
  }

  for (prod = grammar->prods; code > 0; code--) {
    prod = prod->next;
  }
  switch (prod->type) {
    case EXI_PROD_SE:
      frame->in_content = 1;
      return exi_start_element(d, prod->qname);
    case EXI_PROD_AT:
      return exi_attribute(d, prod->qname);
    case EXI_PROD_CH:
      frame->in_content = 1;
      return exi_characters(d, frame->qname);
    default:
      return exi_end_element(d);
  }
}

// EXI header (spec section 5)
static void exi_decode_header(SXMLExiExplorer* d) {
  unsigned int version = 0;
  unsigned int chunk;

  if (d->len >= 1 && d->data[0] == '$') {
    if (d->len < 4 || memcmp(d->data, "$EXI", 4) != 0) {
      d->error = SXMLExplorerErrorMalformedXML;
      return;
    }
    d->pos = 4;
  }
  if (exi_read_raw_bits(d, 2) != 2) {             // Distinguishing bits "10"
    d->error = SXMLExplorerErrorMalformedXML;
    return;
  }
  if (exi_read_raw_bits(d, 1) || exi_read_raw_bits(d, 1)) {
    // Options in the header or a preview version
    if (!d->error) {
      d->error = SXMLExplorerErrorUnsupported;
    }
    return;
  }
  do {
    chunk = exi_read_raw_bits(d, 4);
    version += chunk;
  } while (chunk == 15 && !d->error);
  if (!d->error && version != 0) {
    d->error = SXMLExplorerErrorUnsupported;
  }
  if ((d->options & SXML_EXI_BYTE_ALIGNED) && d->bit != 0) {
    d->bit = 0;
    d->pos++;
  }
}

static unsigned char exi_decode(SXMLExiExplorer* d) {
  unsigned char dtd = (d->options & SXML_EXI_PRESERVE_DTD) != 0;
  unsigned char misc = (d->options & (SXML_EXI_PRESERVE_COMMENTS | SXML_EXI_PRESERVE_PIS)) != 0;
  unsigned char result = SXMLExplorerContinue;
  ExiUri* uri;
  unsigned int i;

  // Initial string table (spec appendix D)
  exi_add_uri(d, "");
  uri = exi_add_uri(d, "xml");
  for (i = 0; uri && i < 4; i++) {
    exi_add_qname(d, uri, exi_xml_names[i]);
  }
  uri = exi_add_uri(d, "xsi");
  for (i = 0; uri && i < 2; i++) {
    exi_add_qname(d, uri, exi_xsi_names[i]);
  }
  d->stack = exi_alloc(d, sizeof(ExiFrame) * SXML_EXI_MAX_DEPTH);

  exi_decode_header(d);

  // Document: SD DocContent
  while (!d->error && result == SXMLExplorerContinue) {
    if (exi_read_bits(d, (dtd || misc) ? 1 : 0) == 0) {
      break;  // SE(*)
    }
    if (exi_read_bits(d, exi_bits_for(dtd + misc)) == 0 && dtd) {
      exi_doctype(d);
    } else {
      result = exi_misc(d);
    }
  }
  if (!d->error && result == SXMLExplorerContinue) {
    result = exi_start_element(d, exi_decode_qname(d));
  }

  while (!d->error && result == SXMLExplorerContinue && d->depth > 0) {
    result = exi_element_event(d);
  }

  // DocEnd: ED
  while (!d->error && result == SXMLExplorerContinue) {
    if (exi_read_bits(d, misc ? 1 : 0) == 0) {
      break;  // ED
    }
    result = exi_misc(d);
  }

  return d->error ? d->error : priv_result(result);
}

// Returns the EXI explorer, or NULL for another kind of explorer
static SXMLExiExplorer* priv_exi(SXMLExplorer* explorer) {
  return (explorer != NULL && explorer->kind == SXML_KIND_EXI) ? (SXMLExiExplorer*)explorer : NULL;
}

// Clear the state of the current run, keeping options and workspace
static void priv_sxml_reset_exi(SXMLExplorer* explorer) {
  SXMLExiExplorer* d = (SXMLExiExplorer*)explorer;
  memset((char*)d + offsetof(SXMLExiExplorer, data), 0,
         sizeof(SXMLExiExplorer) - offsetof(SXMLExiExplorer, data));
}

unsigned int sxml_exi_explorer_size(void) {
  return sizeof(SXMLExiExplorer);
}

SXMLExplorer* sxml_init_exi_explorer(void* memory, unsigned int size) {
  return priv_init_explorer(memory, size, sizeof(SXMLExiExplorer), SXML_KIND_EXI);
}

SXMLExplorer* sxml_make_exi_explorer(void) {
  return priv_make_explorer(sxml_init_exi_explorer, sizeof(SXMLExiExplorer));
}

void sxml_set_exi_options(SXMLExplorer* explorer, unsigned char options) {
  SXMLExiExplorer* d = priv_exi(explorer);
  if (d != NULL) {
    d->options = options;
  }
}

void sxml_set_exi_workspace(SXMLExplorer* explorer, void* workspace, unsigned int size) {
  SXMLExiExplorer* d = priv_exi(explorer);
  if (d != NULL) {
    d->workspace = workspace;
    d->workspace_size = workspace ? size : 0;
  }
}

unsigned char sxml_run_explorer_exi(SXMLExplorer* explorer, const unsigned char* exi, unsigned int len) {
  SXMLExiExplorer* d = priv_exi(explorer);
  unsigned char result;
  unsigned int consumed;

  if (explorer == NULL) {
    return SXMLExplorerErrorMalformedXML;
  }
  explorer->consumed = 0;
  if (exi == NULL || len == 0) {
    return SXMLExplorerErrorMalformedXML;
  }
  if (d == NULL) {
    return SXMLExplorerErrorUnsupported;
  }

  sxml_reset_explorer(explorer);
  d->data = exi;
  d->len = len;

  if (d->workspace != NULL) {
    d->arena = d->workspace;
    d->arena_size = d->workspace_size;
  } else {
    d->arena = malloc(SXML_EXI_WORKSPACE_SIZE);
    if (d->arena == NULL) {
      return SXMLExplorerErrorBufferOverflow;
    }
    d->arena_size = SXML_EXI_WORKSPACE_SIZE;
  }

  result = exi_decode(d);
  consumed = d->pos + (d->bit != 0);

  if (d->workspace == NULL) {
    // The tables pointed into the freed workspace
    free(d->arena);
    sxml_reset_explorer(explorer);
  }
  priv_clear_buffer(explorer);
  explorer->consumed = consumed;
  return result;
}

#endif // SXML_NO_EXI
