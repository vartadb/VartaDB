(function dsbuilder(attr) {
    var host = attr[connectionHelper.attributeServer];
    var port = attr[connectionHelper.attributePort] || "7443";
    var db = attr[connectionHelper.attributeDatabase] || "default";
    return ["jdbc:vartadb://" + host + ":" + port + "/" + db];
})
