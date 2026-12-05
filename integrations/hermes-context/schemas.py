"""Strict model-facing tools. No profile/session/auth/confirmation fields."""
TEXT = {"type": "string", "minLength": 1, "maxLength": 8192}
ID = {"type": "string", "minLength": 1, "maxLength": 255}


def obj(properties, required=()):
    return {"type": "object", "properties": properties, "required": list(required), "additionalProperties": False}


TIME = {"oneOf": [obj({"date": {"type": "string", "maxLength": 10}}, ["date"]), obj({"dateTime": ID, "timeZone": ID}, ["dateTime", "timeZone"])]}
EVENT = obj({"title": {**TEXT, "maxLength": 256}, "start": TIME, "end": TIME, "description": TEXT, "location": {**TEXT, "maxLength": 1024}}, ["title", "start", "end"])
TOOLS = {
    "pocket_context_get": (None, "Read the bound, user-approved Pocket app context and available proposal tools. Unavailable outside a bound context session.", obj({})),
    "pocket_context_prepare_email_reply": ("email.reply.prepare", "Prepare an exact reply to the sender. Does NOT send. Device Ctrl+Enter confirmation is required; never claim delivery from a prepared proposal.", obj({"text": TEXT}, ["text"])),
    "pocket_context_prepare_email_archive": ("email.archive.prepare", "Prepare archive preview for the bound email. Does NOT move/delete mail. Device confirmation required; no trash/folder guessing.", obj({"destinationId": ID, "sourceCollectionId": ID})),
    "pocket_context_prepare_calendar_create": ("calendar.create.prepare", "Prepare a calendar event preview on a verified writable source. Does NOT create it. No attendees. Device confirmation required.", obj({"sourceId": ID, "event": EVENT}, ["sourceId", "event"])),
    "pocket_context_prepare_chat_reply": ("chat.reply.prepare", "Prepare a reply to the bound chat/thread/message. Does NOT send. Device Ctrl+Enter confirmation required.", obj({"text": TEXT}, ["text"])),
    "pocket_context_prepare_word_replace": ("word.replace.prepare", "Prepare a replacement of one unique text passage in the active Word document or selection. An empty replacement deletes the passage. Does not edit; device confirmation is required.", obj({"before": TEXT, "after": {"type": "string", "maxLength": 8192}}, ["before", "after"])),
    "pocket_context_prepare_sheet_update": ("sheet.update.prepare", "Prepare changes to cells or formulas in the active Sheet workbook. Use the captured sheetCells to inspect existing values; empty value clears a cell. Does not edit; device confirmation is required.", obj({"changes": {"type": "array", "minItems": 1, "maxItems": 50, "items": obj({"cell": {"type": "string", "minLength": 2, "maxLength": 4}, "value": {"type": "string", "maxLength": 8192}}, ["cell", "value"])}}, ["changes"])),
    "pocket_context_proposal_status": (None, "Read a bound proposal receipt. Prepared/pending/uncertain is not completion. Never retry domain writes. Optionally wait up to 5 seconds for a changed outcome.", obj({"proposalId": ID, "waitSeconds": {"type": "integer", "minimum": 0, "maximum": 5}}, ["proposalId"])),
}


def validate(schema, value):
    if "oneOf" in schema:
        matches = 0
        for variant in schema["oneOf"]:
            try:
                validate(variant, value)
                matches += 1
            except ValueError:
                pass
        if matches != 1:
            raise ValueError("invalid_arguments")
        return
    kind = schema.get("type")
    if kind == "object":
        if not isinstance(value, dict) or set(value) - set(schema["properties"]) or set(schema["required"]) - set(value):
            raise ValueError("invalid_arguments")
        for key, child in value.items():
            validate(schema["properties"][key], child)
    elif kind == "string":
        if not isinstance(value, str) or len(value) < schema.get("minLength", 0) or len(value.encode("utf-8")) > schema["maxLength"] or "\x00" in value:
            raise ValueError("invalid_arguments")
    elif kind == "array":
        if not isinstance(value, list) or not schema.get("minItems", 0) <= len(value) <= schema["maxItems"]:
            raise ValueError("invalid_arguments")
        for item in value:
            validate(schema["items"], item)
    elif kind == "boolean":
        if type(value) is not bool:
            raise ValueError("invalid_arguments")
    elif kind == "integer":
        if type(value) is not int or not schema["minimum"] <= value <= schema["maximum"]:
            raise ValueError("invalid_arguments")
