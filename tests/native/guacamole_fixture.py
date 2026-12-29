"""Guacamole framing for the ASCII requests shared by the PTY and Windows simulators."""


def instruction(*values):
    return ','.join(f'{len(v)}.{v}' for v in values) + ';'


def parse(text):
    pos = 0
    while pos < len(text):
        values = []
        while True:
            dot = text.index('.', pos)
            size = int(text[pos:dot])
            pos = dot + 1
            values.append(text[pos:pos+size])
            pos += size
            separator = text[pos]
            pos += 1
            if separator == ';':
                break
            assert separator == ','
        yield values
