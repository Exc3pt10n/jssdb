"use strict";

// Fills cells of a saved form as Excel does, without Excel. A workbook is a zip file of XML.

const zlib = require("node:zlib");

/** The files in a zip file, as pairs of name and content. */
function unpack(zip) {
  const end = zip.lastIndexOf(Buffer.from("PK\x05\x06", "latin1"));
  const files = [];
  let at = zip.readUInt32LE(end + 16);
  for (let i = zip.readUInt16LE(end + 10); i > 0; i -= 1) {
    const [method, size, name, extra, comment, start] = [zip.readUInt16LE(at + 10), zip.readUInt32LE(at + 20), ...[28, 30, 32].map((o) => zip.readUInt16LE(at + o)), zip.readUInt32LE(at + 42)];
    const from = start + 30 + zip.readUInt16LE(start + 26) + zip.readUInt16LE(start + 28);
    const packed = zip.subarray(from, from + size);
    files.push([zip.toString("utf8", at + 46, at + 46 + name), method ? zlib.inflateRawSync(packed) : packed]);
    at += 46 + name + extra + comment;
  }
  return files;
}

function pack(files) {
  const [parts, list] = [[], []];
  let at = 0;
  for (const [name, content] of files) {
    const title = Buffer.from(name);
    // From the version needed to the length of the extra field, which both headers have.
    const same = Buffer.alloc(26);
    same.writeUInt16LE(20, 0);
    same.writeUInt32LE(zlib.crc32(content), 10);
    same.writeUInt32LE(content.length, 14);
    same.writeUInt32LE(content.length, 18);
    same.writeUInt16LE(title.length, 22);
    const place = Buffer.alloc(14);
    place.writeUInt32LE(at, 10);
    parts.push(Buffer.from("PK\x03\x04", "latin1"), same, title, content);
    list.push(Buffer.from("PK\x01\x02\x14\x00", "latin1"), same, place, title);
    at += 30 + title.length + content.length;
  }
  const directory = Buffer.concat(list);
  const end = Buffer.alloc(22);
  end.write("PK\x05\x06", "latin1");
  end.writeUInt16LE(files.length, 8);
  end.writeUInt16LE(files.length, 10);
  end.writeUInt32LE(directory.length, 12);
  end.writeUInt32LE(at, 16);
  return Buffer.concat([...parts, directory, end]);
}

/** The workbook with other numbers in some cells of its first sheet, such as `{ D2: 500 }`. */
function fill(workbook, cells) {
  return pack(unpack(workbook).map(([name, content]) => {
    if (name !== "xl/worksheets/sheet1.xml") return [name, content];
    let sheet = content.toString("utf8");
    for (const [cell, value] of Object.entries(cells)) {
      const found = new RegExp(`<c r="${cell}"([^>]*?)(/>|>.*?</c>)`);
      if (!found.test(sheet)) throw new Error(`there is no cell ${cell}`);
      sheet = sheet.replace(found, `<c r="${cell}"$1><v>${value}</v></c>`);
    }
    return [name, Buffer.from(sheet)];
  }));
}

module.exports = { fill };
