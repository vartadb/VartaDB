(function propertiesbuilder(attr) {
    var props = {};
    props["user"] = attr[connectionHelper.attributeUsername];
    props["password"] = attr[connectionHelper.attributePassword];
    props["language"] = attr["v-language"] || "sql";
    if (attr["v-cacert"] && attr["v-cacert"] !== "") {
        props["caCert"] = attr["v-cacert"];
    }
    return props;
})
