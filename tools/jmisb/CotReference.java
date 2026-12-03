import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Instant;
import java.time.LocalDateTime;
import java.time.ZoneOffset;
import java.time.format.DateTimeFormatter;
import java.time.format.DateTimeFormatterBuilder;
import java.time.temporal.ChronoField;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.SortedMap;
import java.util.TreeMap;
import javax.xml.parsers.DocumentBuilderFactory;
import org.jmisb.api.klv.IMisbMessage;
import org.jmisb.api.klv.KlvParser;
import org.jmisb.api.klv.st0601.*;
import org.jmisb.api.klv.st0805.ConversionConfiguration;
import org.jmisb.api.klv.st0805.CotPoint;
import org.jmisb.api.klv.st0805.KlvToCot;
import org.jmisb.api.klv.st0805.PlatformPosition;
import org.jmisb.api.klv.st0805.SensorPointOfInterest;
import org.jmisb.elevation.geoid.Geoid;
import org.w3c.dom.Element;
import org.w3c.dom.NamedNodeMap;
import org.w3c.dom.Node;
import org.w3c.dom.NodeList;

// gen <spec> <out.klv>: one ST 0601 packet per spec line "case-name tag=value ...".
// cot <in.klv> <platform-uid>: jmisb KlvToCot platform and SPI events for each packet, one flattened
// JSON object per line, each with jmisb's EGM96 geoid height at its point.
// flatten <file.xml>...: the same flattened JSON for CoT XML written by another engine.
public class CotReference {
    public static void main(String[] args) throws Exception {
        switch (args[0]) {
            case "gen" -> gen(Path.of(args[1]), Path.of(args[2]));
            case "cot" -> cot(Path.of(args[1]), args[2]);
            case "flatten" -> {
                for (int i = 1; i < args.length; i++) {
                    System.out.println(flatten(Files.readString(Path.of(args[i]))));
                }
            }
            default -> throw new IllegalArgumentException("unknown mode " + args[0]);
        }
    }

    static void gen(Path spec, Path out) throws Exception {
        ByteArrayOutputStream packets = new ByteArrayOutputStream();
        for (String line : Files.readAllLines(spec)) {
            if (line.isBlank()) {
                continue;
            }
            String[] fields = line.trim().split("\t");
            SortedMap<UasDatalinkTag, IUasDatalinkValue> values = new TreeMap<>();
            for (int i = 1; i < fields.length; i++) {
                int eq = fields[i].indexOf('=');
                int tag = Integer.parseInt(fields[i].substring(0, eq));
                values.put(UasDatalinkTag.getTag(tag), value(tag, fields[i].substring(eq + 1)));
            }
            packets.write(new UasDatalinkMessage(values).frameMessage(false));
        }
        Files.write(out, packets.toByteArray());
    }

    static IUasDatalinkValue value(int tag, String v) {
        return switch (tag) {
            case 2 -> new PrecisionTimeStamp(Long.parseLong(v));
            case 3 -> new UasDatalinkString(UasDatalinkString.MISSION_ID, v);
            case 5 -> new PlatformHeadingAngle(Double.parseDouble(v));
            case 10 -> new UasDatalinkString(UasDatalinkString.PLATFORM_DESIGNATION, v);
            case 11 -> new UasDatalinkString(UasDatalinkString.IMAGE_SOURCE_SENSOR, v);
            case 13 -> new SensorLatitude(Double.parseDouble(v));
            case 14 -> new SensorLongitude(Double.parseDouble(v));
            case 15 -> new SensorTrueAltitude(Double.parseDouble(v));
            case 16 -> new HorizontalFov(Double.parseDouble(v));
            case 17 -> new VerticalFov(Double.parseDouble(v));
            case 18 -> new SensorRelativeAzimuth(Double.parseDouble(v));
            case 21 -> new SlantRange(Double.parseDouble(v));
            case 23 -> new FrameCenterLatitude(Double.parseDouble(v));
            case 24 -> new FrameCenterLongitude(Double.parseDouble(v));
            case 25 -> new FrameCenterElevation(Double.parseDouble(v));
            case 40 -> new TargetLocationLatitude(Double.parseDouble(v));
            case 41 -> new TargetLocationLongitude(Double.parseDouble(v));
            case 42 -> new TargetLocationElevation(Double.parseDouble(v));
            case 45 -> new TargetErrorEstimateCe90(Double.parseDouble(v));
            case 46 -> new TargetErrorEstimateLe90(Double.parseDouble(v));
            case 75 -> new SensorEllipsoidHeight(Double.parseDouble(v));
            case 78 -> new FrameCenterHae(Double.parseDouble(v));
            case 104 -> new SensorEllipsoidHeightExtended(Double.parseDouble(v));
            default -> throw new IllegalArgumentException("tag " + tag + " has no encoder here");
        };
    }

    static void cot(Path in, String platformUid) throws Exception {
        ConversionConfiguration configuration = new ConversionConfiguration();
        configuration.setPlatformUidOverride(platformUid);
        KlvToCot converter = new KlvToCot(configuration);
        Geoid geoid = new Geoid();
        for (IMisbMessage message : KlvParser.parseBytes(Files.readAllBytes(in))) {
            UasDatalinkMessage uas = (UasDatalinkMessage) message;
            PlatformPosition platform = converter.getPlatformPosition(uas);
            printWithGeoid(platform.toXml(), platform.getPoint(), geoid);
            SensorPointOfInterest spi = converter.getSensorPointOfInterest(uas);
            printWithGeoid(spi.toXml(), spi.getPoint(), geoid);
        }
    }

    static void printWithGeoid(String xml, CotPoint point, Geoid geoid) throws Exception {
        String json = flatten(xml);
        if (point != null) {
            double height = geoid.getValueBicubic(point.getLat(), point.getLon());
            json = json.substring(0, json.length() - 1) + ",\"calliope/geoid-height\":\"" + height + "\"}";
        }
        System.out.println(json);
    }

    // jmisb writes milliseconds, g2g microseconds: both become epoch microseconds.
    static final DateTimeFormatter COT_TIME =
            new DateTimeFormatterBuilder()
                    .appendPattern("yyyy-MM-dd'T'HH:mm:ss")
                    .optionalStart()
                    .appendFraction(ChronoField.NANO_OF_SECOND, 0, 9, true)
                    .optionalEnd()
                    .appendLiteral('Z')
                    .toFormatter();

    static String flatten(String xml) throws Exception {
        Element event =
                DocumentBuilderFactory.newInstance()
                        .newDocumentBuilder()
                        .parse(new ByteArrayInputStream(xml.getBytes(StandardCharsets.UTF_8)))
                        .getDocumentElement();
        Map<String, String> flat = new TreeMap<>();
        walk(event, "", flat);
        StringBuilder json = new StringBuilder("{");
        for (Map.Entry<String, String> e : flat.entrySet()) {
            if (json.length() > 1) {
                json.append(',');
            }
            json.append(quote(e.getKey())).append(':').append(quote(e.getValue()));
        }
        return json.append('}').toString();
    }

    static void walk(Element element, String prefix, Map<String, String> flat) {
        String path = prefix.isEmpty() ? element.getTagName() : prefix + "/" + element.getTagName();
        flat.put(path, "");
        NamedNodeMap attributes = element.getAttributes();
        for (int i = 0; i < attributes.getLength(); i++) {
            Node a = attributes.item(i);
            String value = a.getNodeValue();
            if (path.equals("event") && List.of("time", "start", "stale").contains(a.getNodeName())) {
                Instant t = LocalDateTime.parse(value, COT_TIME).toInstant(ZoneOffset.UTC);
                value = Long.toString(t.getEpochSecond() * 1_000_000 + t.getNano() / 1_000);
            }
            flat.put(path + "@" + a.getNodeName(), value);
        }
        NodeList children = element.getChildNodes();
        List<String> text = new ArrayList<>();
        for (int i = 0; i < children.getLength(); i++) {
            Node child = children.item(i);
            if (child instanceof Element e) {
                walk(e, path, flat);
            } else if (child.getNodeType() == Node.TEXT_NODE && !child.getNodeValue().isBlank()) {
                text.add(child.getNodeValue());
            }
        }
        if (!text.isEmpty()) {
            flat.put(path + "#text", String.join("", text));
        }
    }

    static String quote(String s) {
        StringBuilder out = new StringBuilder("\"");
        for (char c : s.toCharArray()) {
            switch (c) {
                case '"' -> out.append("\\\"");
                case '\\' -> out.append("\\\\");
                default -> {
                    if (c < 0x20) {
                        out.append(String.format("\\u%04x", (int) c));
                    } else {
                        out.append(c);
                    }
                }
            }
        }
        return out.append('"').toString();
    }
}
